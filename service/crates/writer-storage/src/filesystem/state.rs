//! The backend's operations. Each runs inside one blocking task that owns the
//! lock guard over [`State`].

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use tempfile::NamedTempFile;
use writer_domain::{
    ActivityDump, ActivityRecord, BookScopeChange, Conflict, CreateCheck, DailyActivity, Document,
    DocumentContent, Folder, Item, ItemId, ItemKind, Language, LocalDate, MAX_CONTENT_BYTES,
    Markdown, NewItem, Node, Placement, Position, RecordedActivity, Revision, Title, Tree,
    WorkspaceImportItem, WorkspaceItem, book_root_map,
};

use super::activity::{self, ActivityState};
use super::disk::{self, Disk, FileIdentity, ReadFailure, identity, new_id, sync_dir};
use super::history::{self, FileHashCache};
use super::index::{self, Index, Pending, PendingMove, Previous};
use super::reconcile;
use crate::{Cause, Created, Operation, StoreError, Unreadable, blob_hash_of, revision_of};

/// How many names a new document tries when other programs keep taking them.
const CREATE_ATTEMPTS: usize = 8;
/// How many times a save starts again after an edit made outside Writer.
const SAVE_ATTEMPTS: usize = 3;

/// Document and top-level book-root IDs removed by workspace operations or
/// external reconciliation, queued for `AgentState::on_documents_deleted`.
#[derive(Debug, Default)]
pub(crate) struct DeletedItems {
    pub documents: Vec<ItemId>,
    pub book_roots: Vec<ItemId>,
}

impl DeletedItems {
    pub fn is_empty(&self) -> bool {
        self.documents.is_empty() && self.book_roots.is_empty()
    }

    pub fn extend(&mut self, other: DeletedItems) {
        self.documents.extend(other.documents);
        self.book_roots.extend(other.book_roots);
    }
}

/// Book-scope changes and retired book roots queued by `place`, drained into
/// `AgentState::on_items_moved` before releasing the workspace lock.
#[derive(Debug, Default)]
pub(crate) struct MovedItems {
    pub changes: Vec<BookScopeChange>,
    pub retired_book_roots: Vec<ItemId>,
}

impl MovedItems {
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty() && self.retired_book_roots.is_empty()
    }

    pub fn extend(&mut self, other: MovedItems) {
        self.changes.extend(other.changes);
        self.retired_book_roots.extend(other.retired_book_roots);
    }
}

fn collect_subtree_documents(node: &Node<String>, out: &mut Vec<ItemId>) {
    if node.kind == ItemKind::Document {
        out.push(node.id.clone());
    }
    for child in &node.children {
        collect_subtree_documents(child, out);
    }
}

pub(crate) struct State {
    pub disk: Disk,
    pub index: Index,
    /// Persisted cumulative per-document and daily writing activity metadata.
    pub activity: ActivityState,
    /// A committed change whose record could not be cleared from the index;
    /// every write retries clearing it first.
    pub pending: Option<Pending>,
    /// In-memory stat-keyed cache mapping document `ItemId` to its SHA-256
    /// `BlobHash` or `Unreadable` state (ADR 0015).
    pub hash_cache: FileHashCache,
    /// Documents and book roots removed during this operation, drained into
    /// `AgentState::on_documents_deleted` before releasing the workspace lock.
    pub deleted: DeletedItems,
    /// Documents whose `book_root_id` changed during this operation, drained
    /// into `AgentState::on_items_moved` before releasing the workspace lock.
    pub moved: MovedItems,
    /// Held for the life of the store, including blocking tasks that outlive
    /// a dropped request (`None` only when opened read-only without `.writer/lock`).
    pub _lock: Option<File>,
}

/// The outcome of a read under the shared lock: an answer, or a missing
/// entry that needs reconciling under the exclusive lock.
pub(crate) enum Lookup<T> {
    Found(Result<T, StoreError>),
    Stale,
}

fn io_error(operation: Operation, id: Option<&ItemId>) -> impl Fn(io::Error) -> StoreError + '_ {
    move |error| StoreError::io(operation, id.map(ItemId::as_str), &error)
}

impl State {
    pub fn take_deleted(&mut self) -> DeletedItems {
        std::mem::take(&mut self.deleted)
    }

    pub fn take_moved(&mut self) -> MovedItems {
        std::mem::take(&mut self.moved)
    }

    pub fn top_level_ids(&self) -> BTreeSet<ItemId> {
        self.index
            .roots()
            .iter()
            .map(|node| node.id.clone())
            .collect()
    }

    /// The item's path as names relative to the workspace root.
    pub(crate) fn relative_of(&self, id: &ItemId) -> Option<Vec<String>> {
        self.relative(id)
    }

    fn relative(&self, id: &ItemId) -> Option<Vec<String>> {
        self.index
            .lineage(id)
            .map(|lineage| lineage.into_iter().map(|node| node.data.clone()).collect())
    }

    fn folder_relative(&self, parent_id: Option<&ItemId>) -> Option<Vec<String>> {
        parent_id.map_or(Some(Vec::new()), |id| self.relative(id))
    }

    fn save_index(&self) -> io::Result<()> {
        index::save(&self.disk, &self.index, self.pending.as_ref())
    }

    pub fn reconcile_in_memory(&mut self, operation: Operation) -> Result<(), StoreError> {
        let _ = reconcile::reconcile(&self.disk.root, &mut self.index)
            .map_err(io_error(operation, None))?;
        Ok(())
    }

    pub fn reconcile(&mut self, operation: Operation) -> Result<(), StoreError> {
        let counts = reconcile::reconcile(&self.disk.root, &mut self.index)
            .map_err(io_error(operation, None))?;
        if counts.changed() {
            self.deleted.documents.extend(counts.removed_documents);
            self.deleted.book_roots.extend(counts.removed_book_roots);
            tracing::info!(
                adopted = counts.adopted,
                removed = counts.removed,
                renamed = counts.renamed,
                skipped = counts.skipped,
                unlisted = counts.unlisted,
                "reconciled the workspace index with its folder"
            );
            self.save_index().map_err(io_error(operation, None))?;
        }
        Ok(())
    }

    /// Clears the record of a committed change before any further write, so
    /// no later change can make it look uncommitted.
    fn ensure_clear(&mut self, operation: Operation, id: &ItemId) -> Result<(), StoreError> {
        self.ensure_clear_opt(operation, Some(id))
    }

    pub(crate) fn ensure_clear_opt(
        &mut self,
        operation: Operation,
        id: Option<&ItemId>,
    ) -> Result<(), StoreError> {
        let Some(pending) = self.pending.take() else {
            return Ok(());
        };
        let result = match pending {
            Pending::Create(ref m)
            | Pending::Rename(ref m)
            | Pending::Move(ref m)
            | Pending::Delete(ref m) => sync_dir(disk::parent(&self.disk.abs(&m.source)))
                .and_then(|()| sync_dir(disk::parent(&self.disk.abs(&m.target))))
                .and_then(|()| self.save_index())
                .map_err(|error| (error, pending)),
            Pending::Restore(mut restore) => {
                match history::run_restore_phases(&self.disk, &self.index, &mut restore) {
                    Ok(target_index) => {
                        let prev_index = std::mem::replace(&mut self.index, target_index);
                        match self.save_index() {
                            Ok(()) => {
                                let _ = disk::empty_dir(&self.disk.tmp);
                                let _ = disk::empty_dir(&self.disk.trash);
                                self.hash_cache.clear();
                                Ok(())
                            }
                            Err(error) => {
                                self.index = prev_index;
                                Err((error, Pending::Restore(restore)))
                            }
                        }
                    }
                    Err(error) => Err((error, Pending::Restore(restore))),
                }
            }
        };
        result.map_err(|(error, pending)| {
            self.pending = Some(pending);
            StoreError::io(operation, id.map(ItemId::as_str), &error)
        })
    }

    pub fn workspace(&mut self) -> Result<Vec<WorkspaceItem>, StoreError> {
        self.reconcile(Operation::Workspace)?;
        Ok(self.index.items())
    }

    fn read_document(&self, id: &ItemId) -> Option<Result<Vec<u8>, ReadFailure>> {
        let relative = self.relative(id)?;
        Some(disk::read_stable(&self.disk.abs(&relative)))
    }

    /// An item with a document's revision computed from bytes just read.
    pub fn item(&self, id: &ItemId, kind: ItemKind, operation: Operation) -> Lookup<Item> {
        let Ok(node) = self.index.find(id, kind) else {
            return Lookup::Stale;
        };
        let parent_id = self
            .index
            .position(id)
            .and_then(|position| position.parent_id);
        let title = node.title.clone();
        let language = node.language.unwrap_or_default();
        match kind {
            ItemKind::Folder => Lookup::Found(Ok(Item::Folder(Folder {
                id: id.clone(),
                parent_id,
                title,
            }))),
            ItemKind::Document => match self.read_document(id) {
                Some(Ok(bytes)) => Lookup::Found(Ok(Item::Document(Document {
                    id: id.clone(),
                    parent_id,
                    title,
                    language,
                    revision: revision_of(&bytes),
                    active_writing_seconds: self.activity.document_seconds(id),
                }))),
                None | Some(Err(ReadFailure::Missing)) => Lookup::Stale,
                Some(Err(failure)) => Lookup::Found(Err(read_error(operation, id, failure))),
            },
        }
    }

    fn item_now(
        &self,
        id: &ItemId,
        kind: ItemKind,
        operation: Operation,
    ) -> Result<Item, StoreError> {
        match self.item(id, kind, operation) {
            Lookup::Found(result) => result,
            Lookup::Stale => Err(StoreError::NotFound),
        }
    }

    pub fn content(&self, id: &ItemId) -> Lookup<DocumentContent> {
        if self.index.find(id, ItemKind::Document).is_err() {
            return Lookup::Stale;
        }
        match self.read_document(id) {
            Some(Ok(bytes)) => {
                let revision = revision_of(&bytes);
                Lookup::Found(
                    decode(bytes)
                        .map(|markdown| DocumentContent { markdown, revision })
                        .map_err(|reason| unreadable(id, reason)),
                )
            }
            None | Some(Err(ReadFailure::Missing)) => Lookup::Stale,
            Some(Err(failure)) => Lookup::Found(Err(read_error(Operation::Content, id, failure))),
        }
    }

    pub fn create(&mut self, item: &NewItem) -> Result<Created, StoreError> {
        const OP: Operation = Operation::Create;
        let id = item.id();
        self.ensure_clear(OP, id)?;
        self.reconcile(OP)?;
        let position = match self.index.check_create(item)? {
            CreateCheck::Exists => {
                return self.item_now(id, item.kind(), OP).map(Created::Existing);
            }
            CreateCheck::Insert(position) => position,
        };
        let parent = self
            .folder_relative(position.parent_id.as_ref())
            .ok_or(StoreError::NotFound)?;
        let dir = self.disk.abs(&parent);
        let fail = io_error(OP, Some(id));

        match item.kind() {
            ItemKind::Folder => {
                let temp_name = new_id().to_string();
                let temp_path = self.disk.tmp.join(&temp_name);
                self.disk
                    .step("create.prepare")
                    .and_then(|()| fs::create_dir(&temp_path))
                    .map_err(&fail)?;
                let source_identity = fs::symlink_metadata(&temp_path).map(|meta| identity(&meta));
                let committed = source_identity.and_then(|source_identity| {
                    let name =
                        disk::choose_name(&dir, item.title().as_str(), ItemKind::Folder, None)?;
                    let source = vec![
                        disk::META_DIR.to_owned(),
                        disk::TMP_DIR.to_owned(),
                        temp_name,
                    ];
                    self.insert_and_commit(
                        item,
                        &position,
                        &parent,
                        name,
                        source,
                        source_identity,
                        &mut |from, to| {
                            // `rename` would replace an empty directory; check
                            // under the lock immediately before.
                            if fs::symlink_metadata(to).is_ok() {
                                return Err(io::ErrorKind::AlreadyExists.into());
                            }
                            fs::rename(from, to)
                        },
                    )
                });
                if committed.is_err() {
                    let _ = fs::remove_dir(&temp_path);
                }
                committed.map_err(&fail)?;
            }
            ItemKind::Document => {
                let mut temp = Some(
                    disk::temp_file(&self.disk, item.markdown().as_str().as_bytes(), None)
                        .map_err(&fail)?,
                );
                let temp_path = temp
                    .as_ref()
                    .map(|file| file.path().to_owned())
                    .unwrap_or_default();
                let source_identity = temp
                    .as_ref()
                    .map(|file| file.as_file().metadata().map(|meta| identity(&meta)))
                    .transpose()
                    .map_err(&fail)?
                    .unwrap_or(FileIdentity {
                        device: 0,
                        inode: 0,
                    });
                let temp_name = temp_path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default()
                    .to_owned();
                let source = vec![
                    disk::META_DIR.to_owned(),
                    disk::TMP_DIR.to_owned(),
                    temp_name,
                ];
                let mut persist = |_: &Path, to: &Path| -> io::Result<()> {
                    let file: NamedTempFile = temp
                        .take()
                        .ok_or_else(|| io::Error::other("temporary file consumed"))?;
                    match file.persist_noclobber(to) {
                        Ok(_) => Ok(()),
                        Err(error) => {
                            temp = Some(error.file);
                            Err(error.error)
                        }
                    }
                };
                let mut attempt = 0;
                loop {
                    attempt += 1;
                    let name =
                        disk::choose_name(&dir, item.title().as_str(), ItemKind::Document, None)
                            .map_err(&fail)?;
                    match self.insert_and_commit(
                        item,
                        &position,
                        &parent,
                        name,
                        source.clone(),
                        source_identity,
                        &mut persist,
                    ) {
                        Ok(()) => break,
                        // Another program took the name at the last moment.
                        Err(error)
                            if error.kind() == io::ErrorKind::AlreadyExists
                                && attempt < CREATE_ATTEMPTS => {}
                        Err(error) => return Err(fail(error)),
                    }
                }
            }
        }
        if item.kind() == ItemKind::Document
            && let Some(rel) = self.relative(id)
        {
            let path = self.disk.abs(&rel);
            self.hash_cache.record_hash_for_path(
                id,
                &path,
                blob_hash_of(item.markdown().as_str().as_bytes()),
            );
        }
        self.item_now(id, item.kind(), OP).map(Created::New)
    }

    #[expect(clippy::too_many_arguments, reason = "one call per kind of item")]
    fn insert_and_commit(
        &mut self,
        item: &NewItem,
        position: &Position,
        parent: &[String],
        name: String,
        source: Vec<String>,
        source_identity: FileIdentity,
        rename: &mut dyn FnMut(&Path, &Path) -> io::Result<()>,
    ) -> io::Result<()> {
        let before = self.index.clone();
        let mut target = parent.to_vec();
        target.push(name.clone());
        let node = Node::new(item.id().clone(), item.kind(), item.title().clone(), name)
            .with_language(item.language());
        if self.index.insert(position, node).is_err() {
            return Err(io::ErrorKind::NotFound.into());
        }
        let pending = Pending::Create(PendingMove {
            id: item.id().to_string(),
            source,
            target,
            source_identity,
            previous: None,
        });
        self.commit(pending, before, rename)
    }

    /// Commits a structural change whose new shape is already in the index:
    /// records it, makes its one rename, and clears the record. Before the
    /// rename, a failure restores `before`; after it, the change stands.
    fn commit(
        &mut self,
        pending: Pending,
        before: Index,
        rename: &mut dyn FnMut(&Path, &Path) -> io::Result<()>,
    ) -> io::Result<()> {
        let (source, target) = match &pending {
            Pending::Create(m) | Pending::Rename(m) | Pending::Move(m) | Pending::Delete(m) => {
                (self.disk.abs(&m.source), self.disk.abs(&m.target))
            }
            Pending::Restore(_) => {
                return Err(io::Error::other(
                    "restore uses two-phase execution rather than commit()",
                ));
            }
        };
        self.pending = Some(pending);
        let renamed = self
            .save_index()
            .and_then(|()| self.disk.step("commit.rename"))
            .and_then(|()| rename(&source, &target));
        if let Err(error) = renamed {
            self.index = before;
            self.pending = None;
            if let Err(rollback) = self.save_index() {
                // The record on disk rolls the change back when the store
                // next opens.
                tracing::warn!(error = %rollback.kind(), "cannot rewrite the workspace index after a failed change");
            }
            return Err(error);
        }

        let synced = self
            .disk
            .step("commit.sync")
            .and_then(|()| sync_dir(disk::parent(&source)))
            .and_then(|()| sync_dir(disk::parent(&target)));
        if let Err(error) = synced {
            tracing::error!(error = %error.kind(), "a committed change may not survive power loss");
            return Err(error);
        }
        let record = self.pending.take();
        if let Err(error) = self.save_index() {
            tracing::warn!(error = %error.kind(), "cannot clear a committed change from the workspace index");
            self.pending = record;
        }
        Ok(())
    }

    fn identity_of(
        &self,
        relative: &[String],
        operation: Operation,
        id: &ItemId,
    ) -> Result<FileIdentity, StoreError> {
        match fs::symlink_metadata(self.disk.abs(relative)) {
            Ok(meta) => Ok(identity(&meta)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(StoreError::NotFound),
            Err(error) => Err(StoreError::io(operation, Some(id.as_str()), &error)),
        }
    }

    pub fn rename(
        &mut self,
        id: &ItemId,
        kind: ItemKind,
        title: Title,
    ) -> Result<Item, StoreError> {
        const OP: Operation = Operation::Rename;
        self.ensure_clear(OP, id)?;
        self.reconcile(OP)?;
        let node = self.index.find(id, kind)?;
        let previous_entry = index::entry(node);
        let current = node.data.clone();
        let position = self.index.position(id).ok_or(StoreError::NotFound)?;
        let source = self.relative(id).ok_or(StoreError::NotFound)?;
        let parent = &source[..source.len() - 1];
        let own = self.identity_of(&source, OP, id)?;
        let name = disk::choose_name(
            &self.disk.abs(parent),
            title.as_str(),
            kind,
            Some((&current, own)),
        )
        .map_err(io_error(OP, Some(id)))?;

        let before = self.index.clone();
        let Some(node) = self.index.get_mut(id) else {
            return Err(StoreError::NotFound);
        };
        node.title = title;
        if name == current {
            if let Err(error) = self.save_index() {
                self.index = before;
                return Err(StoreError::io(OP, Some(id.as_str()), &error));
            }
        } else {
            node.data.clone_from(&name);
            let mut target = parent.to_vec();
            target.push(name);
            let pending = Pending::Rename(PendingMove {
                id: id.to_string(),
                source,
                target,
                source_identity: own,
                previous: Some(Previous {
                    parent_id: position.parent_id.map(|parent| parent.to_string()),
                    position: position.index,
                    entry: previous_entry,
                }),
            });
            self.commit(pending, before, &mut |from, to| fs::rename(from, to))
                .map_err(io_error(OP, Some(id)))?;
        }
        self.item_now(id, kind, OP)
    }

    pub fn place(
        &mut self,
        id: &ItemId,
        kind: ItemKind,
        to: &Placement,
    ) -> Result<Item, StoreError> {
        const OP: Operation = Operation::Place;
        self.ensure_clear(OP, id)?;
        self.reconcile(OP)?;
        let check = self.index.check_place(id, kind, to)?;
        if check.is_unchanged() {
            return self.item_now(id, kind, OP);
        }
        let before = self.index.clone();
        if check.from.parent_id == check.to.parent_id {
            // Reordering changes only the index.
            self.index.relocate(id, &check.to);
            if let Err(error) = self.save_index() {
                self.index = before;
                return Err(StoreError::io(OP, Some(id.as_str()), &error));
            }
            return self.item_now(id, kind, OP);
        }

        let old_roots = book_root_map(&self.index.items());
        let old_top_level = self.top_level_ids();
        let node = self.index.find(id, kind)?;
        let previous_entry = index::entry(node);
        let title = node.title.clone();
        let source = self.relative(id).ok_or(StoreError::NotFound)?;
        let parent = self
            .folder_relative(check.to.parent_id.as_ref())
            .ok_or(StoreError::NotFound)?;
        let own = self.identity_of(&source, OP, id)?;
        let name = disk::choose_name(&self.disk.abs(&parent), title.as_str(), kind, None)
            .map_err(io_error(OP, Some(id)))?;

        self.index.relocate(id, &check.to);
        if let Some(node) = self.index.get_mut(id) {
            node.data.clone_from(&name);
        }
        let mut target = parent;
        target.push(name);
        let pending = Pending::Move(PendingMove {
            id: id.to_string(),
            source,
            target,
            source_identity: own,
            previous: Some(Previous {
                parent_id: check.from.parent_id.map(|parent| parent.to_string()),
                position: check.from.index,
                entry: previous_entry,
            }),
        });
        let commit_result = self.commit(pending, before, &mut |from, to| fs::rename(from, to));
        if commit_result.is_ok() || self.pending.is_some() {
            let new_roots = book_root_map(&self.index.items());
            let new_top_level = self.top_level_ids();
            for (doc_id, old_root) in &old_roots {
                if let Some(new_root) = new_roots.get(doc_id)
                    && new_root != old_root
                {
                    self.moved.changes.push(BookScopeChange {
                        document_id: doc_id.clone(),
                        old_book_root_id: old_root.clone(),
                        new_book_root_id: new_root.clone(),
                    });
                }
            }
            for root_id in old_top_level {
                if !new_top_level.contains(&root_id) {
                    self.moved.retired_book_roots.push(root_id);
                }
            }
        }
        commit_result.map_err(io_error(OP, Some(id)))?;
        self.item_now(id, kind, OP)
    }

    pub fn delete(&mut self, id: &ItemId, kind: ItemKind) -> Result<(), StoreError> {
        const OP: Operation = Operation::Delete;
        self.ensure_clear(OP, id)?;
        self.reconcile(OP)?;
        self.index.find(id, kind)?;
        let source = self.relative(id).ok_or(StoreError::NotFound)?;
        let own = self.identity_of(&source, OP, id)?;
        let before = self.index.clone();
        let Some((position, node)) = self.index.remove(id) else {
            return Err(StoreError::NotFound);
        };
        let target = vec![
            disk::META_DIR.to_owned(),
            disk::TRASH_DIR.to_owned(),
            new_id().to_string(),
        ];
        let trashed = self.disk.abs(&target);
        let pending = Pending::Delete(PendingMove {
            id: id.to_string(),
            source,
            target,
            source_identity: own,
            previous: Some(Previous {
                parent_id: position.parent_id.as_ref().map(|parent| parent.to_string()),
                position: position.index,
                entry: index::entry(&node),
            }),
        });
        let commit_result = self.commit(pending, before, &mut |from, to| fs::rename(from, to));
        // If the rename committed (even if dir-sync or clearing `pending` failed),
        // queue the deleted IDs for `AgentState::on_documents_deleted`.
        if commit_result.is_ok() || self.pending.is_some() {
            if position.parent_id.is_none() {
                self.deleted.book_roots.push(node.id.clone());
            }
            let mut removed_docs = Vec::new();
            collect_subtree_documents(&node, &mut removed_docs);
            for doc_id in &removed_docs {
                self.hash_cache.remove(doc_id);
            }
            self.deleted.documents.extend(removed_docs);
        }
        commit_result.map_err(io_error(OP, Some(id)))?;
        if let Err(error) = self
            .disk
            .step("delete.purge")
            .and_then(|()| disk::remove_entry(&trashed))
        {
            // Emptied when the store next opens.
            tracing::warn!(%id, error = %error.kind(), "cannot remove a deleted item from the trash");
        }
        Ok(())
    }

    /// ADR 0005's compare-and-replace, checking the file again immediately
    /// before replacing it so an edit made outside Writer is not overwritten.
    pub fn replace_content(
        &mut self,
        id: &ItemId,
        markdown: &Markdown,
        base: &Revision,
    ) -> Result<Document, StoreError> {
        const OP: Operation = Operation::ReplaceContent;
        self.ensure_clear(OP, id)?;
        if self.index.find(id, ItemKind::Document).is_err() {
            self.reconcile(OP)?;
        }
        let node = self.index.find(id, ItemKind::Document)?;
        let title = node.title.clone();
        let language = node.language.unwrap_or_default();
        let parent_id = self
            .index
            .position(id)
            .and_then(|position| position.parent_id);
        let path = self
            .disk
            .abs(&self.relative(id).ok_or(StoreError::NotFound)?);
        let fail = io_error(OP, Some(id));

        for _ in 0..SAVE_ATTEMPTS {
            let stored = match disk::read_stable(&path) {
                Ok(bytes) => bytes,
                Err(ReadFailure::Missing) => {
                    self.reconcile(OP)?;
                    return Err(StoreError::NotFound);
                }
                Err(failure) => return Err(read_error(OP, id, failure)),
            };
            let current = revision_of(&stored);
            if stored == markdown.as_str().as_bytes() {
                return Ok(Document {
                    id: id.clone(),
                    parent_id,
                    title,
                    language,
                    revision: current,
                    active_writing_seconds: self.activity.document_seconds(id),
                });
            }
            if let Err(reason) = check_bytes(&stored) {
                return Err(unreadable(id, reason));
            }
            if &current != base {
                return Err(StoreError::Conflict(Conflict::StaleRevision));
            }
            let like = fs::metadata(&path).map_err(&fail)?;
            let temp = disk::temp_file(&self.disk, markdown.as_str().as_bytes(), Some(&like))
                .map_err(&fail)?;
            self.disk.step("save.recheck").map_err(&fail)?;
            match disk::read_stable(&path) {
                Ok(again) if again == stored => {}
                // A program outside Writer wrote the file; start again.
                Ok(_) => continue,
                Err(ReadFailure::Missing) => {
                    self.reconcile(OP)?;
                    return Err(StoreError::NotFound);
                }
                Err(failure) => return Err(read_error(OP, id, failure)),
            }
            self.disk.step("save.rename").map_err(&fail)?;
            temp.persist(&path).map_err(|error| fail(error.error))?;
            self.disk
                .step("save.sync")
                .and_then(|()| sync_dir(disk::parent(&path)))
                .map_err(&fail)?;
            let blob_hash = blob_hash_of(markdown.as_str().as_bytes());
            let revision = blob_hash.revision();
            self.hash_cache.record_hash_for_path(id, &path, blob_hash);
            return Ok(Document {
                id: id.clone(),
                parent_id,
                title,
                language,
                revision,
                active_writing_seconds: self.activity.document_seconds(id),
            });
        }
        Err(StoreError::Conflict(Conflict::StaleRevision))
    }

    pub fn replace_language(
        &mut self,
        id: &ItemId,
        language: Language,
    ) -> Result<Document, StoreError> {
        const OP: Operation = Operation::ReplaceLanguage;
        self.ensure_clear(OP, id)?;
        self.reconcile(OP)?;
        let node = self.index.find(id, ItemKind::Document)?;
        if node.language != Some(language) {
            let before = self.index.clone();
            let Some(node) = self.index.get_mut(id) else {
                return Err(StoreError::NotFound);
            };
            node.language = Some(language);
            if let Err(error) = self.save_index() {
                self.index = before;
                return Err(StoreError::io(OP, Some(id.as_str()), &error));
            }
        }
        match self.item_now(id, ItemKind::Document, OP)? {
            Item::Document(document) => Ok(document),
            Item::Folder(_) => Err(StoreError::NotFound),
        }
    }

    pub fn record_activity(
        &mut self,
        record: ActivityRecord,
    ) -> Result<RecordedActivity, StoreError> {
        const OP: Operation = Operation::RecordActivity;
        let doc_id = record.document_id.clone();
        if let Some(node) = self.index.get(&doc_id)
            && node.kind == ItemKind::Folder
        {
            return Err(StoreError::Conflict(Conflict::OtherKind));
        }
        match self.activity.prepare_record(record) {
            Err(conflict) => Err(StoreError::Conflict(conflict)),
            Ok(Err(replayed)) => Ok(replayed),
            Ok(Ok((next, recorded))) => {
                activity::save(&self.disk, &next)
                    .map_err(|error| StoreError::io(OP, Some(doc_id.as_str()), &error))?;
                self.activity = next;
                Ok(recorded)
            }
        }
    }

    pub fn daily_activity(&self, date: &LocalDate) -> DailyActivity {
        self.activity.daily(date)
    }

    pub fn export_activity(&self) -> ActivityDump {
        self.activity.export()
    }

    pub fn import_activity(&mut self, dump: ActivityDump) -> Result<(), StoreError> {
        const OP: Operation = Operation::ImportActivity;
        if !self.activity.is_empty() {
            return Err(StoreError::Conflict(Conflict::NonEmptyDestination));
        }
        if dump.is_empty() {
            return Ok(());
        }
        activity::check_import_consistency(&dump)?;
        let next = ActivityState::from_dump(dump)?;
        activity::save(&self.disk, &next).map_err(|error| StoreError::io(OP, None, &error))?;
        self.activity = next;
        Ok(())
    }

    pub fn import_workspace(&mut self, items: &[WorkspaceImportItem]) -> Result<(), StoreError> {
        const OP: Operation = Operation::ImportWorkspace;
        self.ensure_clear_opt(OP, None)?;
        self.reconcile(OP)?;
        if !self.index.is_empty() {
            return Err(StoreError::Conflict(Conflict::NonEmptyDestination));
        }
        Tree::from_import(items)?;
        if items.is_empty() {
            return Ok(());
        }

        let mut next_index: Index = Tree::new();
        let mut created_roots: Vec<PathBuf> = Vec::new();
        let mut touched_dirs: BTreeSet<PathBuf> = BTreeSet::new();

        let outcome: io::Result<()> = (|| {
            for item in items {
                let parent_rel: Vec<String> = match item.parent_id() {
                    None => Vec::new(),
                    Some(parent_id) => next_index
                        .lineage(parent_id)
                        .ok_or(io::ErrorKind::NotFound)?
                        .into_iter()
                        .map(|node| node.data.clone())
                        .collect(),
                };
                let parent_dir = self.disk.abs(&parent_rel);
                let name = match item {
                    WorkspaceImportItem::Folder { title, .. } => {
                        let name =
                            disk::choose_name(&parent_dir, title.as_str(), ItemKind::Folder, None)?;
                        let target = parent_dir.join(&name);
                        self.disk.step("import.mkdir")?;
                        fs::create_dir(&target)?;
                        if item.parent_id().is_none() {
                            created_roots.push(target);
                        }
                        name
                    }
                    WorkspaceImportItem::Document {
                        title, markdown, ..
                    } => {
                        let mut temp = Some(disk::temp_file(
                            &self.disk,
                            markdown.as_str().as_bytes(),
                            None,
                        )?);
                        let mut attempt = 0;
                        loop {
                            attempt += 1;
                            let name = disk::choose_name(
                                &parent_dir,
                                title.as_str(),
                                ItemKind::Document,
                                None,
                            )?;
                            let target = parent_dir.join(&name);
                            self.disk.step("import.persist")?;
                            let file = temp
                                .take()
                                .ok_or_else(|| io::Error::other("temporary file consumed"))?;
                            match file.persist_noclobber(&target) {
                                Ok(_) => {
                                    if item.parent_id().is_none() {
                                        created_roots.push(target);
                                    }
                                    break name;
                                }
                                Err(err)
                                    if err.error.kind() == io::ErrorKind::AlreadyExists
                                        && attempt < CREATE_ATTEMPTS =>
                                {
                                    temp = Some(err.file);
                                }
                                Err(err) => return Err(err.error),
                            }
                        }
                    }
                };
                touched_dirs.insert(parent_dir);
                let siblings_len = next_index
                    .children(item.parent_id())
                    .ok_or(io::ErrorKind::NotFound)?
                    .len();
                let mut node =
                    Node::new(item.id().clone(), item.kind(), item.title().clone(), name);
                if let Some(language) = item.language() {
                    node = node.with_language(language);
                }
                let position = Position {
                    parent_id: item.parent_id().cloned(),
                    index: siblings_len,
                };
                if next_index.insert(&position, node).is_err() {
                    return Err(io::ErrorKind::NotFound.into());
                }
            }
            for dir in &touched_dirs {
                sync_dir(dir)?;
            }
            index::save(&self.disk, &next_index, None)
        })();

        if let Err(error) = outcome {
            for root in created_roots {
                let _ = disk::remove_entry(&root);
            }
            return Err(StoreError::io(OP, None, &error));
        }
        self.index = next_index;
        self.hash_cache.clear();
        Ok(())
    }
}

/// Settles a structural change recorded in the index when the store last
/// stopped: keeps it if its rename happened, restores the item's previous
/// entry otherwise, or rolls forward a two-phase `"restore"` (ADR 0015).
/// Returns any documents/book roots whose deletion was committed so
/// `AgentState::on_documents_deleted` can catch up on startup.
pub(crate) fn recover(
    disk: &Disk,
    index: &mut Index,
    pending: Pending,
) -> io::Result<DeletedItems> {
    let (is_delete, op_name, m) = match pending {
        Pending::Create(m) => (false, "Create", m),
        Pending::Rename(m) => (false, "Rename", m),
        Pending::Move(m) => (false, "Move", m),
        Pending::Delete(m) => (true, "Delete", m),
        Pending::Restore(mut restore) => {
            let target_index = history::run_restore_phases(disk, index, &mut restore)?;
            *index = target_index;
            tracing::info!(
                commit_id = %restore.commit_id,
                "rolled forward an interrupted restore"
            );
            return Ok(DeletedItems::default());
        }
    };
    let id = ItemId::parse(&m.id).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
    let source = disk.abs(&m.source);
    let target = disk.abs(&m.target);
    let committed = match (disk::present(&source)?, disk::present(&target)?) {
        (_, Some(found)) if found == m.source_identity => Some(true),
        (None, Some(_)) => Some(true),
        (Some(_), _) => Some(false),
        (None, None) => None,
    };
    let mut deleted = DeletedItems::default();
    match committed {
        Some(true) => {
            sync_dir(disk::parent(&source))?;
            sync_dir(disk::parent(&target))?;
            if is_delete
                && let Some(previous) = m.previous
                && let Ok(node) = index::node(previous.entry)
            {
                if previous.parent_id.is_none() {
                    deleted.book_roots.push(node.id.clone());
                }
                collect_subtree_documents(&node, &mut deleted.documents);
            }
        }
        Some(false) => {
            index.remove(&id);
            if let Some(previous) = m.previous {
                let node = index::node(previous.entry)
                    .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
                let position = Position {
                    parent_id: previous
                        .parent_id
                        .and_then(|parent| ItemId::parse(&parent).ok()),
                    index: previous.position,
                };
                if let Err(node) = index.insert(&position, node) {
                    let end = Position {
                        parent_id: None,
                        index: index.roots().len(),
                    };
                    let _ = index.insert(&end, node);
                }
            }
        }
        None => {
            index.remove(&id);
            if is_delete
                && let Some(previous) = m.previous
                && let Ok(node) = index::node(previous.entry)
            {
                if previous.parent_id.is_none() {
                    deleted.book_roots.push(node.id.clone());
                }
                collect_subtree_documents(&node, &mut deleted.documents);
            }
        }
    }
    let outcome = match committed {
        Some(true) => "kept",
        Some(false) => "rolled back",
        None => "dropped",
    };
    tracing::info!(%id, operation = op_name, outcome, "settled an interrupted change");
    Ok(deleted)
}

pub(crate) fn check_bytes(bytes: &[u8]) -> Result<&str, Unreadable> {
    if bytes.len() > MAX_CONTENT_BYTES {
        return Err(Unreadable::TooLarge);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| Unreadable::NotUtf8)?;
    if text.contains('\0') {
        return Err(Unreadable::ContainsNul);
    }
    Ok(text)
}

pub(crate) fn decode(bytes: Vec<u8>) -> Result<Markdown, Unreadable> {
    check_bytes(&bytes)?;
    let text = String::from_utf8(bytes).map_err(|_| Unreadable::NotUtf8)?;
    Markdown::parse(text).map_err(|_| Unreadable::TooLarge)
}

fn unreadable(id: &ItemId, reason: Unreadable) -> StoreError {
    tracing::warn!(%id, %reason, "stored content cannot be served");
    StoreError::Unreadable {
        id: id.clone(),
        reason,
    }
}

fn read_error(operation: Operation, id: &ItemId, failure: ReadFailure) -> StoreError {
    match failure {
        ReadFailure::Missing => StoreError::NotFound,
        ReadFailure::Unstable => {
            StoreError::internal(operation, Some(id.as_str()), Cause::Unstable)
        }
        ReadFailure::Io(error) => StoreError::io(operation, Some(id.as_str()), &error),
    }
}

/// An empty index for a store opened without one.
pub(crate) fn empty() -> Index {
    Tree::new()
}
