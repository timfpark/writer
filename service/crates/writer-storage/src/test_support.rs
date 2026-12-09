//! Lightweight in-memory contract fakes for [`WorkspaceStore`] and
//! [`AgentStore`], compiled under `#[cfg(any(test, feature = "test-support"))]`.
//!
//! Downstream crates enable `writer-storage/test-support` in
//! `[dev-dependencies]` only so unit tests stay free of concrete storage
//! implementation crates. These types are intentionally lightweight test
//! doubles with state seeding, fault injection, call recording, and async hook
//! seams rather than a third full persistence backend.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use writer_domain::{
    AbStats, ActivityDump, ActivityId, ActivityRecord, AgentSettings, AgentStateDump,
    ArtifactEntryId, ArtifactEntryRef, ArtifactKind, ArtifactOverlays, ArtifactOverride,
    ArtifactSlice, ArtifactSuppression, AuditOutcome, AuditRecord, BlobHash, BookArtifactsDump,
    BookScopeChange, CommitCursor, CommitDocument, CommitId, CommitKind, CommitListQuery,
    CommitMessage, CommitRecord, CommitStats, Conflict, CreateCheck, CreatedDismissal,
    CreatedThread, DailyActivity, DailyActivityDump, Dismissal, DismissalId, Document,
    DocumentActivityDump, DocumentContent, DocumentFindings, DocumentFindingsDump, Finding,
    FindingFallbackPrompts, FindingId, FindingWithAudit, FindingsUpdate, Folder, HistoryBlobDump,
    HistoryCommitDump, HistoryDump, HistoryTree, HistoryTreeDump, Item, ItemId, ItemKind, Language,
    LocalDate, Markdown, NewAbOutcome, NewDismissal, NewItem, NewThread, NewTurn, Node,
    OpenThreadState, Page, PageQuery, Placement, ProgressCommitInput, ProgressItemMeta,
    ProgressQuery, ProgressReport, ProseCounts, RecordedActivity, RestoreOutcome,
    ReviewedPassageHash, Revision, SnapshotId, SuggestionOutcome, TextSnapshot, Thread,
    ThreadCursor, ThreadDump, ThreadId, ThreadListQuery, ThreadSummary, Title, Tree, TreeHash,
    Turn, TurnAudit, TurnCompletion, TurnCursor, TurnId, TurnStatus, TurnWithAudit,
    WorkspaceHistoryStatus, WorkspaceImportItem, WorkspaceItem, build_progress_report,
    compute_commit_stats, count_words, next_commit_timestamp, parse_utc_rfc3339_millis,
    resolve_page_limit, utc_rfc3339_now,
};

use crate::history::{
    blob_hash_of, build_tree_objects, canonical_commit_json, commit_id_of, flatten_commit_tree,
    parse_canonical_tree_json,
};
use crate::{
    AgentStore, Created, Operation, StoreError, StoreFuture, WorkspaceStore, artifact_entry_id_of,
    quote_sha256_of, revision_of, snapshot_id_of,
};

/// Async hook invoked before a fake operation runs, allowing unit tests to
/// synchronize tasks (for example with a `Notify` gate) or inject dynamic
/// errors without adding runtime dependencies to `writer-storage`.
pub type OperationHook =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<(), StoreError>> + Send>> + Send + Sync>;

type FaultFactory = Box<dyn Fn() -> StoreError + Send + Sync>;

#[derive(Default)]
struct Controls {
    calls: Vec<Operation>,
    one_shot_faults: BTreeMap<Operation, VecDeque<StoreError>>,
    persistent_faults: BTreeMap<Operation, FaultFactory>,
    hooks: BTreeMap<Operation, OperationHook>,
}

impl Controls {
    fn record_and_take_fault_or_hook(
        &mut self,
        op: Operation,
    ) -> (Option<OperationHook>, Option<StoreError>) {
        self.calls.push(op);
        let hook = self.hooks.get(&op).cloned();
        let fault = self
            .one_shot_faults
            .get_mut(&op)
            .and_then(VecDeque::pop_front)
            .or_else(|| self.persistent_faults.get(&op).map(|factory| factory()));
        (hook, fault)
    }
}

async fn run_controls(controls: &Mutex<Controls>, op: Operation) -> Result<(), StoreError> {
    let (hook, fault) = controls.lock().unwrap().record_and_take_fault_or_hook(op);
    if let Some(hook) = hook {
        hook().await?;
    }
    if let Some(err) = fault {
        return Err(err);
    }
    Ok(())
}

// --- FakeWorkspaceStore ---

#[derive(Default)]
struct WorkspaceState {
    tree: Tree<()>,
    contents: BTreeMap<ItemId, Markdown>,
    blobs: BTreeMap<BlobHash, Markdown>,
    trees: BTreeMap<TreeHash, (Vec<u8>, HistoryTree)>,
    commits: Vec<StoredCommit>,
    head: Option<CommitId>,
    doc_activity_seconds: BTreeMap<ItemId, u64>,
    daily_activity: BTreeMap<LocalDate, DailyActivity>,
    activity_records: BTreeMap<ActivityId, ActivityRecord>,
}

#[derive(Clone)]
struct StoredCommit {
    record: CommitRecord,
    stats: CommitStats,
}

impl WorkspaceState {
    fn item_for(&self, id: &ItemId, kind: ItemKind) -> Result<Item, StoreError> {
        let node = self.tree.find(id, kind)?;
        let parent_id = self.tree.position(id).and_then(|pos| pos.parent_id);
        match node.kind {
            ItemKind::Folder => Ok(Item::Folder(Folder {
                id: node.id.clone(),
                parent_id,
                title: node.title.clone(),
            })),
            ItemKind::Document => {
                let md = self
                    .contents
                    .get(id)
                    .cloned()
                    .unwrap_or_else(Markdown::default);
                Ok(Item::Document(Document {
                    id: node.id.clone(),
                    parent_id,
                    title: node.title.clone(),
                    language: node.language.unwrap_or_default(),
                    revision: revision_of(md.as_str().as_bytes()),
                    active_writing_seconds: self.doc_activity_seconds.get(id).copied().unwrap_or(0),
                }))
            }
        }
    }

    fn current_doc_blobs(&self) -> BTreeMap<ItemId, BlobHash> {
        let mut doc_blobs = BTreeMap::new();
        for item in self.tree.items() {
            if item.kind == ItemKind::Document {
                let md = self
                    .contents
                    .get(&item.id)
                    .map(Markdown::as_str)
                    .unwrap_or("");
                doc_blobs.insert(item.id, blob_hash_of(md.as_bytes()));
            }
        }
        doc_blobs
    }

    fn current_root_tree_hash(&self) -> TreeHash {
        let doc_blobs = self.current_doc_blobs();
        let (root_hash, _) = build_tree_objects(&self.tree, &doc_blobs);
        root_hash
    }

    fn history_status(&self) -> WorkspaceHistoryStatus {
        let latest_manual_commit_id = self
            .commits
            .iter()
            .rev()
            .find(|c| c.record.kind == CommitKind::Commit)
            .map(|c| c.record.id.clone());
        let has_uncommitted_changes = match self.commits.last() {
            Some(head) => self.current_root_tree_hash() != head.record.tree_hash,
            None => !self.tree.is_empty(),
        };
        WorkspaceHistoryStatus {
            head_commit_id: self.head.clone(),
            latest_manual_commit_id,
            has_uncommitted_changes,
        }
    }

    fn record_commit(
        &mut self,
        kind: CommitKind,
        message: Option<CommitMessage>,
    ) -> Result<CommitRecord, StoreError> {
        let doc_blobs = self.current_doc_blobs();
        let (root_hash, built_trees) = build_tree_objects(&self.tree, &doc_blobs);

        if let Some(head) = self.commits.last() {
            if head.record.tree_hash == root_hash {
                return Err(StoreError::Conflict(Conflict::NothingToCommit));
            }
        } else if self.tree.is_empty() {
            return Err(StoreError::Conflict(Conflict::NothingToCommit));
        }

        for item in self.tree.items() {
            if item.kind == ItemKind::Document {
                let md = self
                    .contents
                    .get(&item.id)
                    .cloned()
                    .unwrap_or_else(Markdown::default);
                let hash = blob_hash_of(md.as_str().as_bytes());
                self.blobs.entry(hash).or_insert(md);
            }
        }
        for built in built_trees {
            self.trees
                .entry(built.hash)
                .or_insert((built.canonical_json, built.tree));
        }

        let parent = self.commits.last().map(|c| c.record.clone());
        let parent_id = parent.as_ref().map(|c| c.id.clone());
        let created_at = next_commit_timestamp(parent.as_ref().map(|c| c.created_at.as_str()));
        let canonical = canonical_commit_json(
            &created_at,
            kind,
            message.as_ref(),
            parent_id.as_ref(),
            &root_hash,
        );
        let id = commit_id_of(&canonical);

        let prior_total = parent
            .as_ref()
            .map_or(ProseCounts::default(), |p| ProseCounts {
                words: p.stats.total_words,
                chars: p.stats.total_chars,
            });
        let prior_item_counts: BTreeMap<ItemId, ProseCounts> = self
            .commits
            .last()
            .map(|c| {
                c.stats
                    .items
                    .iter()
                    .map(|i| {
                        (
                            i.item_id.clone(),
                            ProseCounts {
                                words: i.word_count,
                                chars: i.char_count,
                            },
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let stats = compute_commit_stats(
            parent.as_ref().map(|p| &p.tree_hash),
            &root_hash,
            prior_total,
            |h| {
                self.trees
                    .get(h)
                    .map(|(_, t)| t.clone())
                    .ok_or(StoreError::NotFound)
            },
            |b| {
                self.blobs
                    .get(b)
                    .map(|m| m.as_str().to_owned())
                    .ok_or(StoreError::NotFound)
            },
            |item_id| Ok(prior_item_counts.get(item_id).copied()),
        )?;

        let record = CommitRecord {
            id: id.clone(),
            parent_id,
            tree_hash: root_hash,
            kind,
            message,
            created_at,
            stats: stats.delta,
        };
        self.head = Some(id);
        self.commits.push(StoredCommit {
            record: record.clone(),
            stats,
        });
        Ok(record)
    }
}

/// Lightweight in-memory [`WorkspaceStore`] fake for unit tests.
///
/// Cloning shares the same underlying state, call log, faults, and hooks.
#[derive(Clone, Default)]
pub struct FakeWorkspaceStore {
    state: Arc<Mutex<WorkspaceState>>,
    controls: Arc<Mutex<Controls>>,
}

impl FakeWorkspaceStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Seeds a folder directly into the fake's workspace tree without
    /// recording a [`WorkspaceStore`] call.
    pub fn seed_folder(
        &self,
        id: ItemId,
        title: Title,
        placement: Placement,
    ) -> Result<(), StoreError> {
        let mut state = self.state.lock().unwrap();
        let new_item = NewItem::folder(id.clone(), title.clone(), placement);
        match state.tree.check_create(&new_item)? {
            CreateCheck::Exists => Ok(()),
            CreateCheck::Insert(pos) => {
                let _ = state
                    .tree
                    .insert(&pos, Node::new(id, ItemKind::Folder, title, ()));
                Ok(())
            }
        }
    }

    /// Seeds a document directly into the fake's workspace tree without
    /// recording a [`WorkspaceStore`] call.
    pub fn seed_document(
        &self,
        id: ItemId,
        title: Title,
        placement: Placement,
        markdown: Markdown,
        language: Language,
    ) -> Result<Document, StoreError> {
        let mut state = self.state.lock().unwrap();
        let new_item = NewItem::document(
            id.clone(),
            title.clone(),
            placement,
            markdown.clone(),
            language,
        );
        match state.tree.check_create(&new_item)? {
            CreateCheck::Exists => match state.item_for(&id, ItemKind::Document)? {
                Item::Document(doc) => Ok(doc),
                Item::Folder(_) => Err(StoreError::Conflict(Conflict::OtherKind)),
            },
            CreateCheck::Insert(pos) => {
                let _ = state.tree.insert(
                    &pos,
                    Node::new(id.clone(), ItemKind::Document, title, ()).with_language(language),
                );
                state.contents.insert(id.clone(), markdown);
                match state.item_for(&id, ItemKind::Document)? {
                    Item::Document(doc) => Ok(doc),
                    Item::Folder(_) => unreachable!(),
                }
            }
        }
    }

    /// Seeds a daily activity total directly into the fake without recording a call.
    pub fn seed_daily_activity(&self, daily: DailyActivity) {
        self.state
            .lock()
            .unwrap()
            .daily_activity
            .insert(daily.date.clone(), daily);
    }

    /// Returns a snapshot of the fake's current workspace items.
    pub fn workspace_items(&self) -> Vec<WorkspaceItem> {
        self.state.lock().unwrap().tree.items()
    }

    /// Returns a document's stored Markdown, if present.
    pub fn document_content(&self, id: &ItemId) -> Option<Markdown> {
        self.state.lock().unwrap().contents.get(id).cloned()
    }

    /// Returns every [`Operation`] called on this fake, in order.
    pub fn calls(&self) -> Vec<Operation> {
        self.controls.lock().unwrap().calls.clone()
    }

    /// Returns how many times `op` was called on this fake.
    pub fn call_count(&self, op: Operation) -> usize {
        self.controls
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|&&c| c == op)
            .count()
    }

    /// Clears the recorded call log.
    pub fn clear_calls(&self) {
        self.controls.lock().unwrap().calls.clear();
    }

    /// Queues a one-shot error returned by the next call to `op`.
    pub fn fail_next(&self, op: Operation, error: StoreError) {
        self.controls
            .lock()
            .unwrap()
            .one_shot_faults
            .entry(op)
            .or_default()
            .push_back(error);
    }

    /// Configures a persistent error factory returned on every call to `op`.
    pub fn fail_always(
        &self,
        op: Operation,
        factory: impl Fn() -> StoreError + Send + Sync + 'static,
    ) {
        self.controls
            .lock()
            .unwrap()
            .persistent_faults
            .insert(op, Box::new(factory));
    }

    /// Clears all queued and persistent faults.
    pub fn clear_faults(&self) {
        let mut controls = self.controls.lock().unwrap();
        controls.one_shot_faults.clear();
        controls.persistent_faults.clear();
    }

    /// Registers an async hook executed before `op` runs.
    pub fn set_hook(&self, op: Operation, hook: OperationHook) {
        self.controls.lock().unwrap().hooks.insert(op, hook);
    }

    /// Removes all registered hooks.
    pub fn clear_hooks(&self) {
        self.controls.lock().unwrap().hooks.clear();
    }
}

impl WorkspaceStore for FakeWorkspaceStore {
    fn workspace(&self) -> StoreFuture<'_, Vec<WorkspaceItem>> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::Workspace).await?;
            Ok(self.state.lock().unwrap().tree.items())
        })
    }

    fn item(&self, id: ItemId, kind: ItemKind) -> StoreFuture<'_, Item> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::Item).await?;
            self.state.lock().unwrap().item_for(&id, kind)
        })
    }

    fn content(&self, id: ItemId) -> StoreFuture<'_, DocumentContent> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::Content).await?;
            let state = self.state.lock().unwrap();
            let _ = state.tree.find(&id, ItemKind::Document)?;
            let markdown = state
                .contents
                .get(&id)
                .cloned()
                .unwrap_or_else(Markdown::default);
            let revision = revision_of(markdown.as_str().as_bytes());
            Ok(DocumentContent { markdown, revision })
        })
    }

    fn create(&self, item: NewItem) -> StoreFuture<'_, Created> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::Create).await?;
            let mut state = self.state.lock().unwrap();
            match state.tree.check_create(&item)? {
                CreateCheck::Exists => {
                    let existing = state.item_for(item.id(), item.kind())?;
                    Ok(Created::Existing(existing))
                }
                CreateCheck::Insert(pos) => {
                    let id = item.id().clone();
                    let kind = item.kind();
                    let mut node = Node::new(id.clone(), kind, item.title().clone(), ());
                    if kind == ItemKind::Document {
                        node = node.with_language(item.language());
                        state.contents.insert(id.clone(), item.markdown().clone());
                    }
                    state.tree.insert(&pos, node).ok();
                    let created = state.item_for(&id, kind)?;
                    Ok(Created::New(created))
                }
            }
        })
    }

    fn rename(&self, id: ItemId, kind: ItemKind, title: Title) -> StoreFuture<'_, Item> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::Rename).await?;
            let mut state = self.state.lock().unwrap();
            let _ = state.tree.find(&id, kind)?;
            if let Some(node) = state.tree.get_mut(&id) {
                node.title = title;
            }
            state.item_for(&id, kind)
        })
    }

    fn place(&self, id: ItemId, kind: ItemKind, to: Placement) -> StoreFuture<'_, Item> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::Place).await?;
            let mut state = self.state.lock().unwrap();
            let check = state.tree.check_place(&id, kind, &to)?;
            if !check.is_unchanged()
                && let Some((_, node)) = state.tree.remove(&id)
            {
                let _ = state.tree.insert(&check.to, node);
            }
            state.item_for(&id, kind)
        })
    }

    fn replace_content(
        &self,
        id: ItemId,
        markdown: Markdown,
        base: Revision,
    ) -> StoreFuture<'_, Document> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ReplaceContent).await?;
            let mut state = self.state.lock().unwrap();
            let _ = state.tree.find(&id, ItemKind::Document)?;
            let current = state
                .contents
                .get(&id)
                .cloned()
                .unwrap_or_else(Markdown::default);
            let current_rev = revision_of(current.as_str().as_bytes());
            if current.as_str() != markdown.as_str() {
                if current_rev != base {
                    return Err(StoreError::Conflict(Conflict::StaleRevision));
                }
                state.contents.insert(id.clone(), markdown);
            }
            match state.item_for(&id, ItemKind::Document)? {
                Item::Document(doc) => Ok(doc),
                Item::Folder(_) => unreachable!(),
            }
        })
    }

    fn replace_language(&self, id: ItemId, language: Language) -> StoreFuture<'_, Document> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ReplaceLanguage).await?;
            let mut state = self.state.lock().unwrap();
            let _ = state.tree.find(&id, ItemKind::Document)?;
            if let Some(node) = state.tree.get_mut(&id) {
                node.language = Some(language);
            }
            match state.item_for(&id, ItemKind::Document)? {
                Item::Document(doc) => Ok(doc),
                Item::Folder(_) => unreachable!(),
            }
        })
    }

    fn delete(&self, id: ItemId, kind: ItemKind) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::Delete).await?;
            let mut state = self.state.lock().unwrap();
            let _ = state.tree.find(&id, kind)?;
            let (_, removed) = state.tree.remove(&id).ok_or(StoreError::NotFound)?;
            fn collect_ids(node: &Node<()>, out: &mut Vec<ItemId>) {
                out.push(node.id.clone());
                for child in &node.children {
                    collect_ids(child, out);
                }
            }
            let mut removed_ids = Vec::new();
            collect_ids(&removed, &mut removed_ids);
            for rid in removed_ids {
                state.contents.remove(&rid);
            }
            Ok(())
        })
    }

    fn import_workspace(&self, items: Vec<WorkspaceImportItem>) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ImportWorkspace).await?;
            let mut state = self.state.lock().unwrap();
            if !state.tree.is_empty() {
                return Err(StoreError::Conflict(Conflict::NonEmptyDestination));
            }
            let mut seen = BTreeSet::new();
            let mut new_tree = Tree::new();
            let mut new_contents = BTreeMap::new();
            for entry in items {
                let id = entry.id().clone();
                if !seen.insert(id.clone()) {
                    return Err(StoreError::Conflict(Conflict::DuplicateItem));
                }
                let placement = Placement {
                    parent_id: entry.parent_id().cloned(),
                    before_id: None,
                };
                let kind = entry.kind();
                let new_item = match kind {
                    ItemKind::Folder => {
                        NewItem::folder(id.clone(), entry.title().clone(), placement)
                    }
                    ItemKind::Document => NewItem::document(
                        id.clone(),
                        entry.title().clone(),
                        placement,
                        entry.markdown().cloned().unwrap_or_default(),
                        entry.language().unwrap_or_default(),
                    ),
                };
                match new_tree.check_create(&new_item)? {
                    CreateCheck::Exists => {
                        return Err(StoreError::Conflict(Conflict::DuplicateItem));
                    }
                    CreateCheck::Insert(pos) => {
                        let mut node = Node::new(
                            new_item.id().clone(),
                            new_item.kind(),
                            new_item.title().clone(),
                            (),
                        );
                        if kind == ItemKind::Document {
                            node = node.with_language(new_item.language());
                            new_contents.insert(id, entry.markdown().cloned().unwrap_or_default());
                        }
                        let _ = new_tree.insert(&pos, node);
                    }
                }
            }
            state.tree = new_tree;
            state.contents = new_contents;
            Ok(())
        })
    }

    fn workspace_with_history(
        &self,
    ) -> StoreFuture<'_, (Vec<WorkspaceItem>, WorkspaceHistoryStatus)> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::WorkspaceWithHistory).await?;
            let state = self.state.lock().unwrap();
            Ok((state.tree.items(), state.history_status()))
        })
    }

    fn create_commit(&self, message: Option<CommitMessage>) -> StoreFuture<'_, CommitRecord> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::CreateCommit).await?;
            self.state
                .lock()
                .unwrap()
                .record_commit(CommitKind::Commit, message)
        })
    }

    fn create_snapshot(&self) -> StoreFuture<'_, Option<CommitRecord>> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::CreateSnapshot).await?;
            let mut state = self.state.lock().unwrap();
            match state.record_commit(CommitKind::Snapshot, None) {
                Ok(record) => Ok(Some(record)),
                Err(StoreError::Conflict(Conflict::NothingToCommit)) => Ok(None),
                Err(err) => Err(err),
            }
        })
    }

    fn list_commits(&self, query: CommitListQuery) -> StoreFuture<'_, Page<CommitRecord>> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ListCommits).await?;
            let limit = resolve_page_limit(query.limit)?;
            let cursor = match &query.cursor {
                Some(raw) => Some(CommitCursor::decode(
                    raw,
                    query.kind,
                    query.item_id.as_ref(),
                )?),
                None => None,
            };
            let state = self.state.lock().unwrap();
            let mut matching: Vec<&StoredCommit> = state
                .commits
                .iter()
                .rev()
                .filter(|c| query.kind.is_none_or(|k| c.record.kind == k))
                .filter(|c| {
                    query.item_id.as_ref().is_none_or(|target| {
                        c.stats.items.iter().any(|item| &item.item_id == target)
                    })
                })
                .collect();

            if let Some(cur) = cursor {
                if let Some(pos) = matching.iter().position(|c| c.record.id == cur.commit_id) {
                    matching = matching.split_off(pos);
                } else {
                    matching.clear();
                }
            }

            let has_more = matching.len() > limit;
            let next_cursor = if has_more {
                Some(
                    CommitCursor {
                        commit_id: matching[limit].record.id.clone(),
                        kind: query.kind,
                        item_id: query.item_id.clone(),
                    }
                    .encode(),
                )
            } else {
                None
            };
            let items = matching
                .into_iter()
                .take(limit)
                .map(|c| c.record.clone())
                .collect();
            Ok(Page { items, next_cursor })
        })
    }

    fn commit(&self, id: CommitId) -> StoreFuture<'_, CommitRecord> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::GetCommit).await?;
            let state = self.state.lock().unwrap();
            state
                .commits
                .iter()
                .find(|c| c.record.id == id)
                .map(|c| c.record.clone())
                .ok_or(StoreError::NotFound)
        })
    }

    fn commit_tree(&self, id: CommitId) -> StoreFuture<'_, Vec<WorkspaceItem>> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::GetCommitTree).await?;
            let state = self.state.lock().unwrap();
            let commit = state
                .commits
                .iter()
                .find(|c| c.record.id == id)
                .ok_or(StoreError::NotFound)?;
            let flat = flatten_commit_tree(&commit.record.tree_hash, |h| {
                state
                    .trees
                    .get(h)
                    .map(|(_, t)| t.clone())
                    .ok_or(StoreError::NotFound)
            })?;
            Ok(flat.into_iter().map(|i| i.into_workspace_item()).collect())
        })
    }

    fn commit_document(
        &self,
        commit_id: CommitId,
        doc_id: ItemId,
    ) -> StoreFuture<'_, CommitDocument> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::GetCommitDocument).await?;
            let state = self.state.lock().unwrap();
            let commit = state
                .commits
                .iter()
                .find(|c| c.record.id == commit_id)
                .ok_or(StoreError::NotFound)?;
            let flat = flatten_commit_tree(&commit.record.tree_hash, |h| {
                state
                    .trees
                    .get(h)
                    .map(|(_, t)| t.clone())
                    .ok_or(StoreError::NotFound)
            })?;
            let entry = flat
                .into_iter()
                .find(|i| i.kind == ItemKind::Document && i.id == doc_id)
                .ok_or(StoreError::NotFound)?;
            let blob = entry.blob.ok_or(StoreError::NotFound)?;
            let markdown = state
                .blobs
                .get(&blob)
                .cloned()
                .ok_or(StoreError::NotFound)?;
            Ok(CommitDocument {
                id: entry.id,
                commit_id,
                title: entry.title,
                language: entry.language.unwrap_or_default(),
                markdown,
            })
        })
    }

    fn commit_stats(&self, id: CommitId) -> StoreFuture<'_, CommitStats> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::GetCommitStats).await?;
            let state = self.state.lock().unwrap();
            state
                .commits
                .iter()
                .find(|c| c.record.id == id)
                .map(|c| c.stats.clone())
                .ok_or(StoreError::NotFound)
        })
    }

    fn progress(&self, query: ProgressQuery) -> StoreFuture<'_, ProgressReport> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::GetProgress).await?;
            let state = self.state.lock().unwrap();
            let inputs: Vec<ProgressCommitInput> = state
                .commits
                .iter()
                .filter_map(|c| {
                    let ms = parse_utc_rfc3339_millis(&c.record.created_at)?;
                    if ms < query.from_ms || ms > query.to_ms {
                        return None;
                    }
                    let scoped_items = match &query.item_id {
                        None => c.stats.items.clone(),
                        Some(target) => c
                            .stats
                            .items
                            .iter()
                            .filter(|i| &i.item_id == target)
                            .cloned()
                            .collect(),
                    };
                    Some(ProgressCommitInput {
                        commit_id: c.record.id.clone(),
                        kind: c.record.kind,
                        message: c.record.message.clone(),
                        created_at: c.record.created_at.clone(),
                        created_at_ms: ms,
                        delta: c.record.stats,
                        scoped_items,
                    })
                })
                .collect();
            let current_items = state.tree.items();
            let item_meta: BTreeMap<ItemId, ProgressItemMeta> = current_items
                .iter()
                .map(|i| {
                    (
                        i.id.clone(),
                        ProgressItemMeta {
                            title: i.title.clone(),
                            parent_id: i.parent_id.clone(),
                            deleted: false,
                        },
                    )
                })
                .collect();
            let baseline = state
                .commits
                .iter()
                .rev()
                .find(|c| {
                    parse_utc_rfc3339_millis(&c.record.created_at)
                        .is_some_and(|ms| ms < query.from_ms)
                })
                .map_or(ProseCounts::default(), |c| ProseCounts {
                    words: c.record.stats.total_words,
                    chars: c.record.stats.total_chars,
                });
            let report = build_progress_report(&query, baseline, inputs, &item_meta)?;
            Ok(report)
        })
    }

    fn restore_commit(
        &self,
        commit_id: CommitId,
        item_id: Option<ItemId>,
    ) -> StoreFuture<'_, RestoreOutcome> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::RestoreCommit).await?;
            let mut state = self.state.lock().unwrap();
            let target_tree_hash = state
                .commits
                .iter()
                .find(|c| c.record.id == commit_id)
                .map(|c| c.record.tree_hash.clone())
                .ok_or(StoreError::NotFound)?;

            let safety_snapshot_id = match state.record_commit(CommitKind::Snapshot, None) {
                Ok(snap) => Some(snap.id),
                Err(StoreError::Conflict(Conflict::NothingToCommit)) => None,
                Err(err) => return Err(err),
            };

            let flat = flatten_commit_tree(&target_tree_hash, |h| {
                state
                    .trees
                    .get(h)
                    .map(|(_, t)| t.clone())
                    .ok_or(StoreError::NotFound)
            })?;

            match item_id {
                None => {
                    let mut new_tree = Tree::new();
                    let mut new_contents = BTreeMap::new();
                    for entry in flat {
                        let placement = Placement {
                            parent_id: entry.parent_id,
                            before_id: None,
                        };
                        let new_item = match entry.kind {
                            ItemKind::Folder => {
                                NewItem::folder(entry.id.clone(), entry.title, placement)
                            }
                            ItemKind::Document => {
                                let md = entry
                                    .blob
                                    .as_ref()
                                    .and_then(|b| state.blobs.get(b))
                                    .cloned()
                                    .unwrap_or_default();
                                NewItem::document(
                                    entry.id.clone(),
                                    entry.title,
                                    placement,
                                    md,
                                    entry.language.unwrap_or_default(),
                                )
                            }
                        };
                        if let CreateCheck::Insert(pos) = new_tree.check_create(&new_item)? {
                            let mut node = Node::new(
                                new_item.id().clone(),
                                new_item.kind(),
                                new_item.title().clone(),
                                (),
                            );
                            if entry.kind == ItemKind::Document {
                                node = node.with_language(new_item.language());
                                new_contents.insert(entry.id, new_item.markdown().clone());
                            }
                            let _ = new_tree.insert(&pos, node);
                        }
                    }
                    state.tree = new_tree;
                    state.contents = new_contents;
                    Ok(RestoreOutcome {
                        restored_commit_id: commit_id,
                        safety_snapshot_id,
                        restored_item_id: None,
                    })
                }
                Some(target_id) => {
                    let entry = flat
                        .into_iter()
                        .find(|i| i.id == target_id)
                        .ok_or(StoreError::NotFound)?;
                    if entry.kind == ItemKind::Folder {
                        return Err(StoreError::Conflict(Conflict::RestoreTargetConflict));
                    }
                    let md = entry
                        .blob
                        .as_ref()
                        .and_then(|b| state.blobs.get(b))
                        .cloned()
                        .unwrap_or_default();
                    if let Some(existing) = state.tree.get_mut(&target_id) {
                        if existing.kind != ItemKind::Document {
                            return Err(StoreError::Conflict(Conflict::RestoreTargetConflict));
                        }
                        existing.title = entry.title;
                        existing.language = entry.language;
                        state.contents.insert(target_id.clone(), md);
                    } else {
                        let parent_id = entry
                            .parent_id
                            .filter(|pid| state.tree.find(pid, ItemKind::Folder).is_ok());
                        let placement = Placement {
                            parent_id,
                            before_id: None,
                        };
                        let new_item = NewItem::document(
                            entry.id.clone(),
                            entry.title,
                            placement,
                            md.clone(),
                            entry.language.unwrap_or_default(),
                        );
                        if let CreateCheck::Insert(pos) = state.tree.check_create(&new_item)? {
                            let node = Node::new(
                                entry.id.clone(),
                                ItemKind::Document,
                                new_item.title().clone(),
                                (),
                            )
                            .with_language(new_item.language());
                            let _ = state.tree.insert(&pos, node);
                            state.contents.insert(entry.id, md);
                        }
                    }
                    Ok(RestoreOutcome {
                        restored_commit_id: commit_id,
                        safety_snapshot_id,
                        restored_item_id: Some(target_id),
                    })
                }
            }
        })
    }

    fn export_history(&self) -> StoreFuture<'_, HistoryDump> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ExportHistory).await?;
            let state = self.state.lock().unwrap();
            let blobs = state
                .blobs
                .iter()
                .map(|(hash, markdown)| HistoryBlobDump {
                    hash: hash.clone(),
                    markdown: markdown.clone(),
                })
                .collect();
            let trees = state
                .trees
                .iter()
                .map(|(hash, (json, _))| HistoryTreeDump {
                    hash: hash.clone(),
                    canonical_json: String::from_utf8_lossy(json).into_owned(),
                })
                .collect();
            let commits = state
                .commits
                .iter()
                .enumerate()
                .map(|(idx, c)| HistoryCommitDump {
                    id: c.record.id.clone(),
                    seq: idx as u64 + 1,
                    tree_hash: c.record.tree_hash.clone(),
                    parent_id: c.record.parent_id.clone(),
                    kind: c.record.kind,
                    message: c.record.message.clone(),
                    created_at: c.record.created_at.clone(),
                    stats: c.stats.clone(),
                })
                .collect();
            Ok(HistoryDump {
                head: state.head.clone(),
                blobs,
                trees,
                commits,
            })
        })
    }

    fn import_history(&self, dump: HistoryDump) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ImportHistory).await?;
            let mut state = self.state.lock().unwrap();
            if state.head.is_some() || !state.commits.is_empty() {
                return Err(StoreError::Conflict(Conflict::NonEmptyDestination));
            }
            for blob in dump.blobs {
                state.blobs.insert(blob.hash, blob.markdown);
            }
            for tree in dump.trees {
                let bytes = tree.canonical_json.into_bytes();
                let parsed = parse_canonical_tree_json(&bytes).ok_or_else(|| {
                    StoreError::internal(Operation::ImportHistory, None, crate::Cause::Corrupt)
                })?;
                state.trees.insert(tree.hash, (bytes, parsed));
            }
            for commit in dump.commits {
                let record = CommitRecord {
                    id: commit.id,
                    parent_id: commit.parent_id,
                    tree_hash: commit.tree_hash,
                    kind: commit.kind,
                    message: commit.message,
                    created_at: commit.created_at,
                    stats: commit.stats.delta,
                };
                state.commits.push(StoredCommit {
                    record,
                    stats: commit.stats,
                });
            }
            state.head = dump.head;
            Ok(())
        })
    }

    fn record_activity(&self, record: ActivityRecord) -> StoreFuture<'_, RecordedActivity> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::RecordActivity).await?;
            let mut state = self.state.lock().unwrap();
            if let Some(existing) = state.activity_records.get(&record.activity_id) {
                if existing != &record {
                    return Err(StoreError::Conflict(Conflict::DuplicateActivity));
                }
                let doc_secs = state
                    .doc_activity_seconds
                    .get(&record.document_id)
                    .copied()
                    .unwrap_or(0);
                let daily = state
                    .daily_activity
                    .get(&record.local_date)
                    .cloned()
                    .unwrap_or_else(|| DailyActivity::empty(record.local_date.clone()));
                return Ok(RecordedActivity {
                    record,
                    is_new: false,
                    document_active_writing_seconds: doc_secs,
                    daily,
                });
            }
            let _ = state.tree.find(&record.document_id, ItemKind::Document)?;
            let doc_secs = state
                .doc_activity_seconds
                .entry(record.document_id.clone())
                .or_insert(0);
            *doc_secs = doc_secs.saturating_add(record.active_seconds);
            let doc_secs_val = *doc_secs;

            let daily = state
                .daily_activity
                .entry(record.local_date.clone())
                .or_insert_with(|| DailyActivity::empty(record.local_date.clone()));
            daily.words_written = daily.words_written.saturating_add(record.words_written);
            daily.active_writing_seconds = daily
                .active_writing_seconds
                .saturating_add(record.active_seconds);
            let daily_val = daily.clone();

            state
                .activity_records
                .insert(record.activity_id.clone(), record.clone());
            Ok(RecordedActivity {
                record,
                is_new: true,
                document_active_writing_seconds: doc_secs_val,
                daily: daily_val,
            })
        })
    }

    fn daily_activity(&self, date: LocalDate) -> StoreFuture<'_, DailyActivity> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::DailyActivity).await?;
            let state = self.state.lock().unwrap();
            Ok(state
                .daily_activity
                .get(&date)
                .cloned()
                .unwrap_or_else(|| DailyActivity::empty(date)))
        })
    }

    fn export_activity(&self) -> StoreFuture<'_, ActivityDump> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ExportActivity).await?;
            let state = self.state.lock().unwrap();
            Ok(ActivityDump {
                documents: state
                    .doc_activity_seconds
                    .iter()
                    .map(
                        |(document_id, &active_writing_seconds)| DocumentActivityDump {
                            document_id: document_id.clone(),
                            active_writing_seconds,
                        },
                    )
                    .collect(),
                daily: state
                    .daily_activity
                    .values()
                    .map(|d| DailyActivityDump {
                        date: d.date.clone(),
                        words_written: d.words_written,
                        active_writing_seconds: d.active_writing_seconds,
                    })
                    .collect(),
                records: state.activity_records.values().cloned().collect(),
            })
        })
    }

    fn import_activity(&self, dump: ActivityDump) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ImportActivity).await?;
            let mut state = self.state.lock().unwrap();
            if !state.doc_activity_seconds.is_empty()
                || !state.daily_activity.is_empty()
                || !state.activity_records.is_empty()
            {
                return Err(StoreError::Conflict(Conflict::NonEmptyDestination));
            }
            for d in dump.documents {
                state
                    .doc_activity_seconds
                    .insert(d.document_id, d.active_writing_seconds);
            }
            for day in dump.daily {
                state.daily_activity.insert(
                    day.date.clone(),
                    DailyActivity {
                        date: day.date,
                        words_written: day.words_written,
                        active_writing_seconds: day.active_writing_seconds,
                    },
                );
            }
            for rec in dump.records {
                state.activity_records.insert(rec.activity_id.clone(), rec);
            }
            Ok(())
        })
    }
}

// --- FakeAgentStore ---

#[derive(Default)]
struct AgentState {
    snapshots: BTreeMap<SnapshotId, TextSnapshot>,
    threads: BTreeMap<ThreadId, Thread>,
    turns: BTreeMap<ThreadId, Vec<TurnWithAudit>>,
    findings: BTreeMap<ItemId, Vec<FindingWithAudit>>,
    dismissals: BTreeMap<ItemId, Vec<Dismissal>>,
    reviewed_hashes: BTreeMap<ItemId, Vec<ReviewedPassageHash>>,
    settings: AgentSettings,
    ab_stats: AbStats,
    artifact_slices: Vec<ArtifactSlice>,
    artifact_overrides: BTreeMap<ArtifactEntryId, ArtifactOverride>,
    artifact_suppressions: BTreeMap<ArtifactEntryId, ArtifactSuppression>,
    open_thread_states: BTreeMap<ArtifactEntryId, OpenThreadState>,
}

impl AgentState {
    fn put_snapshot_inner(&mut self, content: Markdown) -> TextSnapshot {
        let bytes = content.as_str().as_bytes();
        let snapshot_id = snapshot_id_of(bytes);
        let byte_length = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        let word_count = u32::try_from(count_words(content.as_str())).unwrap_or(u32::MAX);
        self.snapshots
            .entry(snapshot_id.clone())
            .or_insert_with(|| TextSnapshot {
                snapshot_id,
                content,
                word_count,
                byte_length,
                created_at: utc_rfc3339_now(),
            })
            .clone()
    }
}

/// Lightweight in-memory [`AgentStore`] fake for unit tests.
///
/// Cloning shares the same underlying state, call log, faults, and hooks.
#[derive(Clone, Default)]
pub struct FakeAgentStore {
    state: Arc<Mutex<AgentState>>,
    controls: Arc<Mutex<Controls>>,
}

impl FakeAgentStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Seeds a text snapshot directly into the fake without recording a call.
    pub fn seed_snapshot(&self, content: Markdown) -> TextSnapshot {
        self.state.lock().unwrap().put_snapshot_inner(content)
    }

    /// Seeds a chat thread directly into the fake without recording a call.
    pub fn seed_thread(&self, thread: Thread) {
        let id = thread.id.clone();
        let mut state = self.state.lock().unwrap();
        state.threads.insert(id.clone(), thread);
        state.turns.entry(id).or_default();
    }

    /// Seeds a turn with its audit record into an existing thread.
    pub fn seed_turn(&self, thread_id: ThreadId, turn: TurnWithAudit) {
        let mut state = self.state.lock().unwrap();
        let entry = state.turns.entry(thread_id.clone()).or_default();
        entry.push(turn);
        let count = entry.len() as u32;
        if let Some(thread) = state.threads.get_mut(&thread_id) {
            thread.turn_count = count;
        }
    }

    /// Seeds findings for a document without recording a call.
    pub fn seed_findings(&self, document_id: ItemId, findings: Vec<FindingWithAudit>) {
        self.state
            .lock()
            .unwrap()
            .findings
            .insert(document_id, findings);
    }

    /// Seeds a dismissal for a document without recording a call.
    pub fn seed_dismissal(&self, dismissal: Dismissal) {
        self.state
            .lock()
            .unwrap()
            .dismissals
            .entry(dismissal.document_id.clone())
            .or_default()
            .push(dismissal);
    }

    /// Seeds reviewed passage hashes for a document without recording a call.
    pub fn seed_reviewed_hashes(&self, document_id: ItemId, hashes: Vec<ReviewedPassageHash>) {
        self.state
            .lock()
            .unwrap()
            .reviewed_hashes
            .insert(document_id, hashes);
    }

    /// Seeds persisted agent settings without recording a call.
    pub fn seed_settings(&self, settings: AgentSettings) {
        self.state.lock().unwrap().settings = settings;
    }

    /// Seeds persisted A/B statistics without recording a call.
    pub fn seed_ab_stats(&self, stats: AbStats) {
        self.state.lock().unwrap().ab_stats = stats;
    }

    /// Seeds an artifact slice without recording a call.
    pub fn seed_artifact_slice(&self, slice: ArtifactSlice) {
        let mut state = self.state.lock().unwrap();
        state.artifact_slices.retain(|s| {
            !(s.book_root_id == slice.book_root_id
                && s.document_id == slice.document_id
                && s.artifact_kind == slice.artifact_kind)
        });
        state.artifact_slices.push(slice);
    }

    /// Seeds an artifact override without recording a call.
    pub fn seed_artifact_override(&self, entry: ArtifactOverride) {
        self.state
            .lock()
            .unwrap()
            .artifact_overrides
            .insert(entry.entry_id.clone(), entry);
    }

    /// Returns a snapshot of stored text snapshots.
    pub fn snapshots(&self) -> Vec<TextSnapshot> {
        self.state
            .lock()
            .unwrap()
            .snapshots
            .values()
            .cloned()
            .collect()
    }

    /// Returns a stored thread, if present.
    pub fn thread(&self, id: &ThreadId) -> Option<Thread> {
        self.state.lock().unwrap().threads.get(id).cloned()
    }

    /// Returns stored turns for a thread.
    pub fn turns(&self, id: &ThreadId) -> Vec<Turn> {
        self.state
            .lock()
            .unwrap()
            .turns
            .get(id)
            .map(|list| list.iter().map(|t| t.turn.clone()).collect())
            .unwrap_or_default()
    }

    /// Returns stored findings for a document.
    pub fn findings(&self, document_id: &ItemId) -> Vec<Finding> {
        self.state
            .lock()
            .unwrap()
            .findings
            .get(document_id)
            .map(|list| list.iter().map(|f| f.finding.clone()).collect())
            .unwrap_or_default()
    }

    /// Returns stored dismissals for a document.
    pub fn dismissals(&self, document_id: &ItemId) -> Vec<Dismissal> {
        self.state
            .lock()
            .unwrap()
            .dismissals
            .get(document_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Returns stored reviewed passage hashes for a document.
    pub fn reviewed_hashes_for(&self, document_id: &ItemId) -> Vec<ReviewedPassageHash> {
        self.state
            .lock()
            .unwrap()
            .reviewed_hashes
            .get(document_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Returns the currently stored agent settings.
    pub fn settings(&self) -> AgentSettings {
        self.state.lock().unwrap().settings.clone()
    }

    /// Returns the currently stored A/B statistics.
    pub fn ab_stats(&self) -> AbStats {
        self.state.lock().unwrap().ab_stats.clone()
    }

    /// Returns every [`Operation`] called on this fake, in order.
    pub fn calls(&self) -> Vec<Operation> {
        self.controls.lock().unwrap().calls.clone()
    }

    /// Returns how many times `op` was called on this fake.
    pub fn call_count(&self, op: Operation) -> usize {
        self.controls
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|&&c| c == op)
            .count()
    }

    /// Clears the recorded call log.
    pub fn clear_calls(&self) {
        self.controls.lock().unwrap().calls.clear();
    }

    /// Queues a one-shot error returned by the next call to `op`.
    pub fn fail_next(&self, op: Operation, error: StoreError) {
        self.controls
            .lock()
            .unwrap()
            .one_shot_faults
            .entry(op)
            .or_default()
            .push_back(error);
    }

    /// Configures a persistent error factory returned on every call to `op`.
    pub fn fail_always(
        &self,
        op: Operation,
        factory: impl Fn() -> StoreError + Send + Sync + 'static,
    ) {
        self.controls
            .lock()
            .unwrap()
            .persistent_faults
            .insert(op, Box::new(factory));
    }

    /// Clears all queued and persistent faults.
    pub fn clear_faults(&self) {
        let mut controls = self.controls.lock().unwrap();
        controls.one_shot_faults.clear();
        controls.persistent_faults.clear();
    }

    /// Registers an async hook executed before `op` runs.
    pub fn set_hook(&self, op: Operation, hook: OperationHook) {
        self.controls.lock().unwrap().hooks.insert(op, hook);
    }

    /// Removes all registered hooks.
    pub fn clear_hooks(&self) {
        self.controls.lock().unwrap().hooks.clear();
    }
}

impl AgentStore for FakeAgentStore {
    fn put_snapshot(&self, content: Markdown) -> StoreFuture<'_, TextSnapshot> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::PutSnapshot).await?;
            Ok(self.state.lock().unwrap().put_snapshot_inner(content))
        })
    }

    fn get_snapshot(&self, id: &SnapshotId) -> StoreFuture<'_, TextSnapshot> {
        let id = id.clone();
        Box::pin(async move {
            run_controls(&self.controls, Operation::GetSnapshot).await?;
            self.state
                .lock()
                .unwrap()
                .snapshots
                .get(&id)
                .cloned()
                .ok_or(StoreError::NotFound)
        })
    }

    fn list_threads(&self, query: ThreadListQuery) -> StoreFuture<'_, Page<ThreadSummary>> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ListThreads).await?;
            let limit = resolve_page_limit(query.limit)?;
            let cursor = match &query.cursor {
                Some(raw) => Some(ThreadCursor::decode(raw, query.document_id.as_ref())?),
                None => None,
            };
            let state = self.state.lock().unwrap();
            let mut list: Vec<Thread> = state
                .threads
                .values()
                .filter(|t| {
                    query
                        .document_id
                        .as_ref()
                        .is_none_or(|doc| &t.document_id == doc)
                })
                .cloned()
                .collect();
            list.sort_by(|a, b| {
                b.last_activity_at
                    .cmp(&a.last_activity_at)
                    .then_with(|| b.id.cmp(&a.id))
            });
            if let Some(cur) = cursor {
                list.retain(|t| {
                    (t.last_activity_at.as_str(), t.id.as_str())
                        < (cur.last_activity_at.as_str(), cur.thread_id.as_str())
                });
            }
            let has_more = list.len() > limit;
            list.truncate(limit);
            let next_cursor = if has_more {
                list.last().map(|last| {
                    ThreadCursor {
                        document_id: query.document_id.clone(),
                        last_activity_at: last.last_activity_at.clone(),
                        thread_id: last.id.clone(),
                    }
                    .encode()
                })
            } else {
                None
            };
            Ok(Page {
                items: list,
                next_cursor,
            })
        })
    }

    fn create_thread(&self, input: NewThread) -> StoreFuture<'_, CreatedThread> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::CreateThread).await?;
            let mut state = self.state.lock().unwrap();
            if let Some(existing) = state.threads.get(&input.id) {
                return Ok(CreatedThread::Existing(existing.clone()));
            }
            if let Some(fid) = &input.finding_id
                && let Some(existing) = state
                    .threads
                    .values()
                    .find(|t| t.finding_id.as_ref() == Some(fid))
            {
                return Ok(CreatedThread::Existing(existing.clone()));
            }
            let now = utc_rfc3339_now();
            let thread = Thread {
                id: input.id.clone(),
                document_id: input.document_id,
                document_title: input.document_title,
                document_deleted: false,
                finding_id: input.finding_id,
                pinned_finding: input.pinned_finding,
                title: input.title,
                unread: false,
                streaming: false,
                last_turn_document_snapshot_id: None,
                last_turn_draft_snapshot_id: None,
                turn_count: 0,
                created_at: now.clone(),
                last_activity_at: now,
            };
            state.threads.insert(input.id.clone(), thread.clone());
            state.turns.entry(input.id).or_default();
            Ok(CreatedThread::New(thread))
        })
    }

    fn get_thread(&self, id: ThreadId) -> StoreFuture<'_, Thread> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::GetThread).await?;
            self.state
                .lock()
                .unwrap()
                .threads
                .get(&id)
                .cloned()
                .ok_or(StoreError::NotFound)
        })
    }

    fn list_turns(&self, id: ThreadId, page: PageQuery) -> StoreFuture<'_, Page<Turn>> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ListTurns).await?;
            let limit = resolve_page_limit(page.limit)?;
            let after_seq = match &page.cursor {
                Some(raw) => Some(TurnCursor::decode(raw, &id)?.sequence),
                None => None,
            };
            let state = self.state.lock().unwrap();
            if !state.threads.contains_key(&id) {
                return Err(StoreError::NotFound);
            }
            let mut list: Vec<Turn> = state
                .turns
                .get(&id)
                .map(|entries| {
                    entries
                        .iter()
                        .map(|e| e.turn.clone())
                        .filter(|t| after_seq.is_none_or(|seq| t.sequence > seq))
                        .collect()
                })
                .unwrap_or_default();
            let has_more = list.len() > limit;
            list.truncate(limit);
            let next_cursor = if has_more {
                list.last().map(|last| {
                    TurnCursor {
                        thread_id: id.clone(),
                        sequence: last.sequence,
                    }
                    .encode()
                })
            } else {
                None
            };
            Ok(Page {
                items: list,
                next_cursor,
            })
        })
    }

    fn begin_turn(&self, input: NewTurn) -> StoreFuture<'_, Turn> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::BeginTurn).await?;
            let mut state = self.state.lock().unwrap();
            for snap in input.snapshots {
                state.put_snapshot_inner(snap);
            }
            let Some(thread) = state.threads.get(&input.thread_id) else {
                return Err(StoreError::NotFound);
            };
            if thread.streaming {
                return Err(StoreError::Conflict(Conflict::StreamActive));
            }
            let turns = state.turns.entry(input.thread_id.clone()).or_default();
            if turns.iter().any(|t| t.turn.id == input.id) {
                return Err(StoreError::Conflict(Conflict::DuplicateTurn));
            }
            let seq = turns.len() as u32 + 1;
            let now = utc_rfc3339_now();
            let turn = Turn {
                id: input.id,
                thread_id: input.thread_id.clone(),
                sequence: seq,
                initiator: input.initiator,
                user_message: input.user_message,
                assistant_reply: String::new(),
                status: TurnStatus::Streaming,
                error_code: None,
                draft_snapshot_id: input.draft_snapshot_id.clone(),
                continued_against_current_draft: input.continued_against_current_draft,
                selection: input.selection,
                added_documents: input.added_documents,
                what_it_read: input.what_it_read.clone(),
                created_at: now.clone(),
                completed_at: None,
            };
            let audit = AuditRecord {
                what_it_read: input.what_it_read,
                prompt_digest: input.prompt_digest,
                outcome: AuditOutcome::Completed,
                error_code: None,
                started_at: now.clone(),
                completed_at: None,
                metrics: None,
            };
            turns.push(TurnWithAudit {
                turn: turn.clone(),
                audit,
                suggestion_outcome: None,
            });
            if let Some(thread) = state.threads.get_mut(&input.thread_id) {
                if let Some(title) = input.document_title {
                    thread.document_title = title;
                }
                thread.streaming = true;
                thread.turn_count = seq;
                thread.last_turn_document_snapshot_id = Some(input.document_snapshot_id);
                thread.last_turn_draft_snapshot_id = Some(input.draft_snapshot_id);
                thread.last_activity_at = now;
            }
            Ok(turn)
        })
    }

    fn finish_turn(&self, update: TurnCompletion) -> StoreFuture<'_, Turn> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::FinishTurn).await?;
            let mut state = self.state.lock().unwrap();
            let now = utc_rfc3339_now();
            let outcome = match update.status {
                TurnStatus::Completed => AuditOutcome::Completed,
                TurnStatus::Stopped => AuditOutcome::Stopped,
                TurnStatus::Failed | TurnStatus::Streaming => AuditOutcome::Failed,
            };
            let turns = state
                .turns
                .get_mut(&update.thread_id)
                .ok_or(StoreError::NotFound)?;
            let entry = turns
                .iter_mut()
                .find(|t| t.turn.id == update.turn_id)
                .ok_or(StoreError::NotFound)?;
            entry.turn.assistant_reply = update.assistant_reply;
            entry.turn.status = update.status;
            entry.turn.error_code = update.error_code;
            entry.turn.what_it_read = update.what_it_read.clone();
            entry.turn.draft_snapshot_id = update.draft_snapshot_id.clone();
            entry.turn.completed_at = Some(now.clone());

            entry.audit.what_it_read = update.what_it_read;
            entry.audit.prompt_digest = update.prompt_digest;
            entry.audit.outcome = outcome;
            entry.audit.error_code = update.error_code;
            entry.audit.completed_at = Some(now.clone());
            entry.audit.metrics = update.metrics;
            let result = entry.turn.clone();

            if let Some(thread) = state.threads.get_mut(&update.thread_id) {
                thread.streaming = false;
                if update.status == TurnStatus::Completed {
                    thread.unread = true;
                }
                thread.last_turn_document_snapshot_id = Some(update.document_snapshot_id);
                thread.last_turn_draft_snapshot_id = Some(update.draft_snapshot_id);
                thread.last_activity_at = now;
            }
            Ok(result)
        })
    }

    fn mark_thread_read(&self, id: ThreadId, read: bool) -> StoreFuture<'_, Thread> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::MarkThreadRead).await?;
            let mut state = self.state.lock().unwrap();
            let thread = state.threads.get_mut(&id).ok_or(StoreError::NotFound)?;
            thread.unread = !read;
            Ok(thread.clone())
        })
    }

    fn thread_audit(&self, id: ThreadId) -> StoreFuture<'_, Vec<TurnAudit>> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ThreadAudit).await?;
            let state = self.state.lock().unwrap();
            if !state.threads.contains_key(&id) {
                return Err(StoreError::NotFound);
            }
            Ok(state
                .turns
                .get(&id)
                .map(|entries| {
                    entries
                        .iter()
                        .map(|e| TurnAudit {
                            turn_id: e.turn.id.clone(),
                            sequence: e.turn.sequence,
                            audit: e.audit.clone(),
                        })
                        .collect()
                })
                .unwrap_or_default())
        })
    }

    fn delete_thread(&self, id: ThreadId) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::DeleteThread).await?;
            let mut state = self.state.lock().unwrap();
            if state.threads.remove(&id).is_none() {
                return Err(StoreError::NotFound);
            }
            state.turns.remove(&id);
            Ok(())
        })
    }

    fn list_document_findings(&self, document_id: ItemId) -> StoreFuture<'_, DocumentFindings> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ListDocumentFindings).await?;
            let state = self.state.lock().unwrap();
            let items = state
                .findings
                .get(&document_id)
                .map(|list| list.iter().map(|f| f.finding.clone()).collect())
                .unwrap_or_default();
            Ok(DocumentFindings {
                items,
                reader_reaction: None,
            })
        })
    }

    fn replace_document_findings(&self, update: FindingsUpdate) -> StoreFuture<'_, Vec<Finding>> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ReplaceDocumentFindings).await?;
            let mut state = self.state.lock().unwrap();
            for snap in update.snapshots {
                state.put_snapshot_inner(snap);
            }
            let dismissed: BTreeSet<(writer_domain::BackgroundAgent, String)> = state
                .dismissals
                .get(&update.document_id)
                .map(|list| {
                    list.iter()
                        .map(|d| (d.agent, d.quote_sha256.clone()))
                        .collect()
                })
                .unwrap_or_default();

            let replaced_agents: BTreeSet<_> = if update.replaced_agents.is_empty() {
                writer_domain::BackgroundAgent::PAUSE_AGENTS
                    .into_iter()
                    .collect()
            } else {
                update.replaced_agents.into_iter().collect()
            };
            let replaced_hashes: Option<BTreeSet<String>> = update
                .replaced_passage_hashes
                .map(|hashes| hashes.into_iter().collect());
            let active_hashes: Option<BTreeSet<String>> = update
                .active_passage_hashes
                .map(|hashes| hashes.into_iter().collect());

            let list = state
                .findings
                .entry(update.document_id.clone())
                .or_default();
            list.retain(|existing| {
                if let Some(active) = &active_hashes
                    && !existing.finding.passages.is_empty()
                    && !existing
                        .finding
                        .passages
                        .iter()
                        .any(|p| active.contains(&p.content_hash))
                {
                    return false;
                }
                if !replaced_agents.contains(&existing.finding.agent) {
                    return true;
                }
                match &replaced_hashes {
                    None => false,
                    Some(targeted) => !existing
                        .finding
                        .passages
                        .iter()
                        .any(|p| targeted.contains(&p.content_hash)),
                }
            });

            let now = utc_rfc3339_now();
            for mut f in update.findings {
                let is_dismissed = f
                    .finding
                    .passages
                    .iter()
                    .any(|p| dismissed.contains(&(f.finding.agent, quote_sha256_of(&p.quote))));
                if is_dismissed {
                    continue;
                }
                if f.finding.created_at.is_empty() {
                    f.finding.created_at = now.clone();
                }
                list.push(f);
            }
            Ok(list.iter().map(|f| f.finding.clone()).collect())
        })
    }

    fn finding_audit(&self, id: FindingId) -> StoreFuture<'_, AuditRecord> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::FindingAudit).await?;
            let state = self.state.lock().unwrap();
            for list in state.findings.values() {
                if let Some(found) = list.iter().find(|f| f.finding.id == id) {
                    return Ok(found.audit.clone());
                }
            }
            Err(StoreError::NotFound)
        })
    }

    fn delete_finding(&self, id: FindingId) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::DeleteFinding).await?;
            let mut state = self.state.lock().unwrap();
            let mut removed = false;
            for list in state.findings.values_mut() {
                let before = list.len();
                list.retain(|f| f.finding.id != id);
                if list.len() != before {
                    removed = true;
                }
            }
            if removed {
                Ok(())
            } else {
                Err(StoreError::NotFound)
            }
        })
    }

    fn list_dismissals(&self, document_id: ItemId) -> StoreFuture<'_, Vec<Dismissal>> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ListDismissals).await?;
            Ok(self
                .state
                .lock()
                .unwrap()
                .dismissals
                .get(&document_id)
                .cloned()
                .unwrap_or_default())
        })
    }

    fn create_dismissal(&self, input: NewDismissal) -> StoreFuture<'_, CreatedDismissal> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::CreateDismissal).await?;
            let mut state = self.state.lock().unwrap();
            let list = state
                .dismissals
                .entry(input.document_id.clone())
                .or_default();
            if let Some(existing) = list.iter().find(|d| {
                d.id == input.id || (d.agent == input.agent && d.quote_sha256 == input.quote_sha256)
            }) {
                return Ok(CreatedDismissal::Existing(existing.clone()));
            }
            let dismissal = Dismissal {
                id: input.id,
                document_id: input.document_id.clone(),
                agent: input.agent,
                quote: input.quote,
                quote_sha256: input.quote_sha256.clone(),
                dismissed_at: utc_rfc3339_now(),
            };
            list.push(dismissal.clone());

            if let Some(findings) = state.findings.get_mut(&input.document_id) {
                findings.retain(|f| {
                    !(f.finding.agent == input.agent
                        && f.finding
                            .passages
                            .iter()
                            .any(|p| quote_sha256_of(&p.quote) == input.quote_sha256))
                });
            }
            Ok(CreatedDismissal::New(dismissal))
        })
    }

    fn delete_dismissal(&self, document_id: ItemId, id: DismissalId) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::DeleteDismissal).await?;
            let mut state = self.state.lock().unwrap();
            let list = state
                .dismissals
                .get_mut(&document_id)
                .ok_or(StoreError::NotFound)?;
            let before = list.len();
            list.retain(|d| d.id != id);
            if list.len() == before {
                return Err(StoreError::NotFound);
            }
            Ok(())
        })
    }

    fn reviewed_hashes(&self, document_id: ItemId) -> StoreFuture<'_, Vec<ReviewedPassageHash>> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ReviewedHashes).await?;
            Ok(self
                .state
                .lock()
                .unwrap()
                .reviewed_hashes
                .get(&document_id)
                .cloned()
                .unwrap_or_default())
        })
    }

    fn record_reviewed_hashes(
        &self,
        document_id: ItemId,
        hashes: Vec<ReviewedPassageHash>,
        active_passage_hashes: Option<Vec<String>>,
    ) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::RecordReviewedHashes).await?;
            let mut state = self.state.lock().unwrap();
            let list = state.reviewed_hashes.entry(document_id).or_default();
            if let Some(active) = active_passage_hashes {
                let keep: BTreeSet<String> = active.into_iter().collect();
                list.retain(|h| keep.contains(&h.passage_content_hash));
            }
            let now = utc_rfc3339_now();
            for mut h in hashes {
                if h.reviewed_at.is_empty() {
                    h.reviewed_at = now.clone();
                }
                list.retain(|existing| {
                    !(existing.passage_content_hash == h.passage_content_hash
                        && existing.agent == h.agent
                        && existing.prompt_version == h.prompt_version)
                });
                list.push(h);
            }
            Ok(())
        })
    }

    fn get_settings(&self) -> StoreFuture<'_, AgentSettings> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::GetSettings).await?;
            Ok(self.state.lock().unwrap().settings.clone())
        })
    }

    fn replace_settings(&self, settings: AgentSettings) -> StoreFuture<'_, AgentSettings> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ReplaceSettings).await?;
            let mut state = self.state.lock().unwrap();
            state.settings = settings.clone();
            Ok(settings)
        })
    }

    fn get_ab_stats(&self) -> StoreFuture<'_, AbStats> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::GetAbStats).await?;
            Ok(self.state.lock().unwrap().ab_stats.clone())
        })
    }

    fn record_ab_outcome(&self, _outcome: NewAbOutcome) -> StoreFuture<'_, AbStats> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::RecordAbOutcome).await?;
            Ok(self.state.lock().unwrap().ab_stats.clone())
        })
    }

    fn record_finding_acted(
        &self,
        finding_id: FindingId,
        _fallback_prompts: FindingFallbackPrompts,
    ) -> StoreFuture<'_, AbStats> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::RecordFindingActed).await?;
            let mut state = self.state.lock().unwrap();
            let mut found = false;
            for list in state.findings.values_mut() {
                for f in list.iter_mut() {
                    if f.finding.id == finding_id {
                        f.acted_recorded = true;
                        found = true;
                    }
                }
            }
            if !found {
                return Err(StoreError::NotFound);
            }
            Ok(state.ab_stats.clone())
        })
    }

    fn record_turn_suggestion_outcome(
        &self,
        thread_id: ThreadId,
        turn_id: TurnId,
        outcome: SuggestionOutcome,
        _fallback_prompt: Option<(String, String)>,
    ) -> StoreFuture<'_, AbStats> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::RecordTurnSuggestionOutcome).await?;
            let mut state = self.state.lock().unwrap();
            let turns = state
                .turns
                .get_mut(&thread_id)
                .ok_or(StoreError::NotFound)?;
            let turn = turns
                .iter_mut()
                .find(|t| t.turn.id == turn_id)
                .ok_or(StoreError::NotFound)?;
            turn.suggestion_outcome = Some(outcome);
            Ok(state.ab_stats.clone())
        })
    }

    fn list_artifact_book_roots(&self) -> StoreFuture<'_, Vec<ItemId>> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ListArtifactBookRoots).await?;
            let state = self.state.lock().unwrap();
            let mut roots = BTreeSet::new();
            for s in &state.artifact_slices {
                roots.insert(s.book_root_id.clone());
            }
            for o in state.artifact_overrides.values() {
                roots.insert(o.book_root_id.clone());
            }
            for s in state.artifact_suppressions.values() {
                roots.insert(s.book_root_id.clone());
            }
            for t in state.open_thread_states.values() {
                roots.insert(t.book_root_id.clone());
            }
            Ok(roots.into_iter().collect())
        })
    }

    fn list_artifact_slices(
        &self,
        book_root_id: ItemId,
        kind: Option<ArtifactKind>,
    ) -> StoreFuture<'_, Vec<ArtifactSlice>> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ListArtifactSlices).await?;
            let state = self.state.lock().unwrap();
            Ok(state
                .artifact_slices
                .iter()
                .filter(|s| {
                    s.book_root_id == book_root_id && kind.is_none_or(|k| s.artifact_kind == k)
                })
                .cloned()
                .collect())
        })
    }

    fn replace_artifact_slice(&self, mut slice: ArtifactSlice) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ReplaceArtifactSlice).await?;
            if slice.extracted_at.is_empty() {
                slice.extracted_at = utc_rfc3339_now();
            }
            let mut state = self.state.lock().unwrap();
            state.artifact_slices.retain(|s| {
                !(s.book_root_id == slice.book_root_id
                    && s.document_id == slice.document_id
                    && s.artifact_kind == slice.artifact_kind)
            });
            state.artifact_slices.push(slice);
            Ok(())
        })
    }

    fn list_artifact_overlays(&self, book_root_id: ItemId) -> StoreFuture<'_, ArtifactOverlays> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ListArtifactOverlays).await?;
            let state = self.state.lock().unwrap();
            Ok(ArtifactOverlays {
                overrides: state
                    .artifact_overrides
                    .values()
                    .filter(|o| o.book_root_id == book_root_id)
                    .cloned()
                    .collect(),
                suppressions: state
                    .artifact_suppressions
                    .values()
                    .filter(|s| s.book_root_id == book_root_id)
                    .cloned()
                    .collect(),
                open_thread_states: state
                    .open_thread_states
                    .values()
                    .filter(|t| t.book_root_id == book_root_id)
                    .cloned()
                    .collect(),
            })
        })
    }

    fn resolve_artifact_entry(
        &self,
        entry_id: &ArtifactEntryId,
    ) -> StoreFuture<'_, ArtifactEntryRef> {
        let entry_id = entry_id.clone();
        Box::pin(async move {
            run_controls(&self.controls, Operation::ResolveArtifactEntry).await?;
            let state = self.state.lock().unwrap();
            for slice in &state.artifact_slices {
                if let Some(entry) = slice.entries.iter().find(|e| e.entry_id == entry_id) {
                    return Ok(ArtifactEntryRef {
                        entry_id,
                        book_root_id: slice.book_root_id.clone(),
                        artifact_kind: slice.artifact_kind,
                        entry_key: entry.entry_key.clone(),
                    });
                }
            }
            if let Some(o) = state.artifact_overrides.get(&entry_id) {
                return Ok(ArtifactEntryRef {
                    entry_id,
                    book_root_id: o.book_root_id.clone(),
                    artifact_kind: o.artifact_kind,
                    entry_key: o.entry_key.clone(),
                });
            }
            if let Some(s) = state.artifact_suppressions.get(&entry_id) {
                return Ok(ArtifactEntryRef {
                    entry_id,
                    book_root_id: s.book_root_id.clone(),
                    artifact_kind: s.artifact_kind,
                    entry_key: s.entry_key.clone(),
                });
            }
            if let Some(t) = state.open_thread_states.get(&entry_id) {
                return Ok(ArtifactEntryRef {
                    entry_id,
                    book_root_id: t.book_root_id.clone(),
                    artifact_kind: ArtifactKind::OpenThreads,
                    entry_key: t.entry_key.clone(),
                });
            }
            Err(StoreError::NotFound)
        })
    }

    fn replace_artifact_override(&self, mut entry: ArtifactOverride) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ReplaceArtifactOverride).await?;
            if entry.edited_at.is_empty() {
                entry.edited_at = utc_rfc3339_now();
            }
            let mut state = self.state.lock().unwrap();
            state.artifact_suppressions.remove(&entry.entry_id);
            state
                .artifact_overrides
                .insert(entry.entry_id.clone(), entry);
            Ok(())
        })
    }

    fn delete_artifact_override(&self, entry_id: &ArtifactEntryId) -> StoreFuture<'_, ()> {
        let entry_id = entry_id.clone();
        Box::pin(async move {
            run_controls(&self.controls, Operation::DeleteArtifactOverride).await?;
            self.state
                .lock()
                .unwrap()
                .artifact_overrides
                .remove(&entry_id);
            Ok(())
        })
    }

    fn suppress_artifact_entry(&self, mut suppression: ArtifactSuppression) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::SuppressArtifactEntry).await?;
            if suppression.deleted_at.is_empty() {
                suppression.deleted_at = utc_rfc3339_now();
            }
            let mut state = self.state.lock().unwrap();
            state.artifact_overrides.remove(&suppression.entry_id);
            state
                .artifact_suppressions
                .insert(suppression.entry_id.clone(), suppression);
            Ok(())
        })
    }

    fn replace_open_thread_state(&self, mut open_state: OpenThreadState) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ReplaceOpenThreadState).await?;
            if open_state.updated_at.is_empty() {
                open_state.updated_at = utc_rfc3339_now();
            }
            self.state
                .lock()
                .unwrap()
                .open_thread_states
                .insert(open_state.entry_id.clone(), open_state);
            Ok(())
        })
    }

    fn on_items_moved(
        &self,
        moves: &[BookScopeChange],
        retired_book_roots: &[ItemId],
    ) -> StoreFuture<'_, ()> {
        let moves = moves.to_vec();
        let retired: BTreeSet<ItemId> = retired_book_roots.iter().cloned().collect();
        Box::pin(async move {
            run_controls(&self.controls, Operation::OnItemsMoved).await?;
            let mut state = self.state.lock().unwrap();
            for change in &moves {
                for slice in &mut state.artifact_slices {
                    if slice.document_id == change.document_id
                        && slice.book_root_id == change.old_book_root_id
                    {
                        slice.book_root_id = change.new_book_root_id.clone();
                        for entry in &mut slice.entries {
                            entry.entry_id = artifact_entry_id_of(
                                &change.new_book_root_id,
                                slice.artifact_kind,
                                &entry.entry_key,
                            );
                        }
                    }
                }
            }
            if !retired.is_empty() {
                state
                    .artifact_slices
                    .retain(|s| !retired.contains(&s.book_root_id));
                state
                    .artifact_overrides
                    .retain(|_, o| !retired.contains(&o.book_root_id));
                state
                    .artifact_suppressions
                    .retain(|_, s| !retired.contains(&s.book_root_id));
                state
                    .open_thread_states
                    .retain(|_, t| !retired.contains(&t.book_root_id));
            }
            Ok(())
        })
    }

    fn on_documents_deleted(
        &self,
        document_ids: &[ItemId],
        deleted_book_roots: &[ItemId],
    ) -> StoreFuture<'_, ()> {
        let deleted_docs: BTreeSet<ItemId> = document_ids.iter().cloned().collect();
        let deleted_roots: BTreeSet<ItemId> = deleted_book_roots.iter().cloned().collect();
        Box::pin(async move {
            run_controls(&self.controls, Operation::OnDocumentsDeleted).await?;
            let mut state = self.state.lock().unwrap();
            for thread in state.threads.values_mut() {
                if deleted_docs.contains(&thread.document_id) {
                    thread.document_deleted = true;
                }
            }
            for doc in &deleted_docs {
                state.findings.remove(doc);
                state.dismissals.remove(doc);
                state.reviewed_hashes.remove(doc);
            }
            state.artifact_slices.retain(|s| {
                !deleted_docs.contains(&s.document_id) && !deleted_roots.contains(&s.book_root_id)
            });
            if !deleted_roots.is_empty() {
                state
                    .artifact_overrides
                    .retain(|_, o| !deleted_roots.contains(&o.book_root_id));
                state
                    .artifact_suppressions
                    .retain(|_, s| !deleted_roots.contains(&s.book_root_id));
                state
                    .open_thread_states
                    .retain(|_, t| !deleted_roots.contains(&t.book_root_id));
            }
            Ok(())
        })
    }

    fn export_agent_state(&self) -> StoreFuture<'_, AgentStateDump> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ExportAgentState).await?;
            let state = self.state.lock().unwrap();
            let snapshots = state.snapshots.values().cloned().collect();
            let threads = state
                .threads
                .values()
                .map(|thread| ThreadDump {
                    thread: thread.clone(),
                    turns: state.turns.get(&thread.id).cloned().unwrap_or_default(),
                })
                .collect();

            let mut finding_docs: BTreeSet<ItemId> = BTreeSet::new();
            finding_docs.extend(state.findings.keys().cloned());
            finding_docs.extend(state.dismissals.keys().cloned());
            finding_docs.extend(state.reviewed_hashes.keys().cloned());
            let findings = finding_docs
                .into_iter()
                .map(|document_id| DocumentFindingsDump {
                    findings: state
                        .findings
                        .get(&document_id)
                        .cloned()
                        .unwrap_or_default(),
                    dismissals: state
                        .dismissals
                        .get(&document_id)
                        .cloned()
                        .unwrap_or_default(),
                    reviewed_hashes: state
                        .reviewed_hashes
                        .get(&document_id)
                        .cloned()
                        .unwrap_or_default(),
                    document_id,
                })
                .collect();

            let mut book_roots = BTreeSet::new();
            for s in &state.artifact_slices {
                book_roots.insert(s.book_root_id.clone());
            }
            for o in state.artifact_overrides.values() {
                book_roots.insert(o.book_root_id.clone());
            }
            for s in state.artifact_suppressions.values() {
                book_roots.insert(s.book_root_id.clone());
            }
            for t in state.open_thread_states.values() {
                book_roots.insert(t.book_root_id.clone());
            }
            let artifacts = book_roots
                .into_iter()
                .map(|book_root_id| BookArtifactsDump {
                    slices: state
                        .artifact_slices
                        .iter()
                        .filter(|s| s.book_root_id == book_root_id)
                        .cloned()
                        .collect(),
                    overlays: ArtifactOverlays {
                        overrides: state
                            .artifact_overrides
                            .values()
                            .filter(|o| o.book_root_id == book_root_id)
                            .cloned()
                            .collect(),
                        suppressions: state
                            .artifact_suppressions
                            .values()
                            .filter(|s| s.book_root_id == book_root_id)
                            .cloned()
                            .collect(),
                        open_thread_states: state
                            .open_thread_states
                            .values()
                            .filter(|t| t.book_root_id == book_root_id)
                            .cloned()
                            .collect(),
                    },
                    book_root_id,
                })
                .collect();

            Ok(AgentStateDump {
                snapshots,
                threads,
                findings,
                artifacts,
                settings: state.settings.clone(),
                ab_stats: state.ab_stats.clone(),
            })
        })
    }

    fn import_agent_state(&self, dump: AgentStateDump) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            run_controls(&self.controls, Operation::ImportAgentState).await?;
            let mut state = self.state.lock().unwrap();
            if !state.snapshots.is_empty()
                || !state.threads.is_empty()
                || !state.findings.is_empty()
                || !state.artifact_slices.is_empty()
            {
                return Err(StoreError::Conflict(Conflict::NonEmptyDestination));
            }
            for snap in dump.snapshots {
                state.snapshots.insert(snap.snapshot_id.clone(), snap);
            }
            for td in dump.threads {
                state.turns.insert(td.thread.id.clone(), td.turns);
                state.threads.insert(td.thread.id.clone(), td.thread);
            }
            for df in dump.findings {
                if !df.findings.is_empty() {
                    state.findings.insert(df.document_id.clone(), df.findings);
                }
                if !df.dismissals.is_empty() {
                    state
                        .dismissals
                        .insert(df.document_id.clone(), df.dismissals);
                }
                if !df.reviewed_hashes.is_empty() {
                    state
                        .reviewed_hashes
                        .insert(df.document_id, df.reviewed_hashes);
                }
            }
            for book in dump.artifacts {
                state.artifact_slices.extend(book.slices);
                for o in book.overlays.overrides {
                    state.artifact_overrides.insert(o.entry_id.clone(), o);
                }
                for s in book.overlays.suppressions {
                    state.artifact_suppressions.insert(s.entry_id.clone(), s);
                }
                for t in book.overlays.open_thread_states {
                    state.open_thread_states.insert(t.entry_id.clone(), t);
                }
            }
            state.settings = dump.settings;
            state.ab_stats = dump.ab_stats;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use writer_domain::{
        ActivityId, BackgroundAgent, BlockKind, FindingPassage, NewDismissal, ReadSource,
        ReadSourceKind, ReadingScope, STATS_VERSION, TriggerKind, TurnInitiator, WhatItRead,
    };

    use super::*;
    use crate::Cause;

    fn item_id(n: u32) -> ItemId {
        ItemId::parse(&format!("a0000000-0000-4000-8000-{n:012x}")).unwrap()
    }

    fn thread_id(n: u32) -> ThreadId {
        ThreadId::parse(&format!("b0000000-0000-4000-8000-{n:012x}")).unwrap()
    }

    fn turn_id(n: u32) -> TurnId {
        TurnId::parse(&format!("c0000000-0000-4000-8000-{n:012x}")).unwrap()
    }

    fn finding_id(n: u32) -> FindingId {
        FindingId::parse(&format!("d0000000-0000-4000-8000-{n:012x}")).unwrap()
    }

    fn dismissal_id(n: u32) -> DismissalId {
        DismissalId::parse(&format!("e0000000-0000-4000-8000-{n:012x}")).unwrap()
    }

    fn title(text: &str) -> Title {
        Title::parse(text).unwrap()
    }

    fn md(text: &str) -> Markdown {
        Markdown::parse(text).unwrap()
    }

    #[tokio::test]
    async fn fake_workspace_store_supports_seeding_crud_history_and_activity() {
        let store = FakeWorkspaceStore::new();
        store
            .seed_folder(item_id(1), title("Book"), Placement::default())
            .unwrap();
        let seeded = store
            .seed_document(
                item_id(2),
                title("Chapter 1"),
                Placement {
                    parent_id: Some(item_id(1)),
                    before_id: None,
                },
                md("The lantern glowed.\n"),
                Language::En,
            )
            .unwrap();
        assert_eq!(store.calls().len(), 0);

        // Revision check rejects stale base and accepts matching base.
        let stale = store
            .replace_content(item_id(2), md("Updated text.\n"), revision_of(b"different"))
            .await;
        assert!(matches!(
            stale,
            Err(StoreError::Conflict(Conflict::StaleRevision))
        ));

        let saved = store
            .replace_content(
                item_id(2),
                md("The brass lantern glowed.\n"),
                seeded.revision,
            )
            .await
            .unwrap();
        assert_eq!(saved.revision, revision_of(b"The brass lantern glowed.\n"));

        // Commit and snapshot round-trip.
        let c1 = store
            .create_commit(Some(CommitMessage::parse("First").unwrap()))
            .await
            .unwrap();
        assert_eq!(c1.stats.total_words, 4);
        assert!(store.create_snapshot().await.unwrap().is_none());

        let doc_at_c1 = store
            .commit_document(c1.id.clone(), item_id(2))
            .await
            .unwrap();
        assert_eq!(doc_at_c1.markdown.as_str(), "The brass lantern glowed.\n");
        let stats = store.commit_stats(c1.id).await.unwrap();
        assert_eq!(stats.stats_version, STATS_VERSION);

        // Activity deduplication.
        let rec = ActivityRecord {
            activity_id: ActivityId::parse("f0000000-0000-4000-8000-000000000001").unwrap(),
            document_id: item_id(2),
            local_date: LocalDate::parse("2026-12-09").unwrap(),
            active_seconds: 30,
            words_written: 12,
        };
        let first = store.record_activity(rec.clone()).await.unwrap();
        assert!(first.is_new);
        assert_eq!(first.document_active_writing_seconds, 30);
        let replay = store.record_activity(rec).await.unwrap();
        assert!(!replay.is_new);
        assert_eq!(replay.document_active_writing_seconds, 30);
        assert_eq!(store.call_count(Operation::RecordActivity), 2);
    }

    #[tokio::test]
    async fn fake_workspace_store_fault_injection_and_hooks() {
        let store = FakeWorkspaceStore::new();
        let hook_hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hook_hits);
        store.set_hook(
            Operation::Workspace,
            Arc::new(move || {
                let hits = Arc::clone(&hits_clone);
                Box::pin(async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            }),
        );

        store.fail_next(
            Operation::Workspace,
            StoreError::internal(Operation::Workspace, None, Cause::Corrupt),
        );
        assert!(matches!(
            store.workspace().await,
            Err(StoreError::Internal(_))
        ));
        assert!(store.workspace().await.unwrap().is_empty());
        assert_eq!(hook_hits.load(Ordering::SeqCst), 2);

        store.fail_always(Operation::CreateSnapshot, || {
            StoreError::internal(Operation::CreateSnapshot, None, Cause::Task)
        });
        assert!(matches!(
            store.create_snapshot().await,
            Err(StoreError::Internal(_))
        ));
        assert!(matches!(
            store.create_snapshot().await,
            Err(StoreError::Internal(_))
        ));
        store.clear_faults();
        assert!(store.create_snapshot().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn fake_agent_store_supports_threads_findings_dismissals_faults_and_hooks() {
        let store = FakeAgentStore::new();
        let snap = store.seed_snapshot(md("Harbor rain tapped the glass.\n"));
        assert_eq!(store.calls().len(), 0);
        assert_eq!(
            store.get_snapshot(&snap.snapshot_id).await.unwrap().content,
            snap.content
        );

        let created = store
            .create_thread(NewThread {
                id: thread_id(1),
                document_id: item_id(1),
                document_title: title("Harbor"),
                finding_id: None,
                pinned_finding: None,
                title: title("Pacing"),
            })
            .await
            .unwrap();
        assert!(created.is_new());

        let wir = WhatItRead {
            sources: vec![ReadSource {
                kind: ReadSourceKind::Document,
                document_id: Some(item_id(1)),
                title: Some("Harbor".to_owned()),
                scope: Some(ReadingScope::Whole),
                snapshot_id: Some(snap.snapshot_id.clone()),
                artifact_kind: None,
                word_count: 5,
                label: "Harbor · whole · 5 words".to_owned(),
            }],
            reason: "Writer message".to_owned(),
            trigger: TriggerKind::WriterMessage,
            model: "scripted".to_owned(),
            prompt_version: Some("conversation-grounded@test".to_owned()),
            total_words: 5,
            dropped_history_turns: 0,
        };
        store
            .begin_turn(NewTurn {
                id: turn_id(1),
                thread_id: thread_id(1),
                initiator: TurnInitiator::Writer,
                user_message: "Check tone.".to_owned(),
                document_title: None,
                document_snapshot_id: snap.snapshot_id.clone(),
                draft_snapshot_id: snap.snapshot_id.clone(),
                continued_against_current_draft: false,
                selection: None,
                added_documents: vec![],
                what_it_read: wir.clone(),
                prompt_digest: None,
                snapshots: vec![],
            })
            .await
            .unwrap();

        // Concurrent turn while streaming fails with StreamActive.
        let concurrent = store
            .begin_turn(NewTurn {
                id: turn_id(2),
                thread_id: thread_id(1),
                initiator: TurnInitiator::Writer,
                user_message: "Second.".to_owned(),
                document_title: None,
                document_snapshot_id: snap.snapshot_id.clone(),
                draft_snapshot_id: snap.snapshot_id.clone(),
                continued_against_current_draft: false,
                selection: None,
                added_documents: vec![],
                what_it_read: wir.clone(),
                prompt_digest: None,
                snapshots: vec![],
            })
            .await;
        assert!(matches!(
            concurrent,
            Err(StoreError::Conflict(Conflict::StreamActive))
        ));

        store
            .finish_turn(TurnCompletion {
                thread_id: thread_id(1),
                turn_id: turn_id(1),
                assistant_reply: "Tone feels crisp.".to_owned(),
                status: TurnStatus::Completed,
                error_code: None,
                what_it_read: wir.clone(),
                prompt_digest: None,
                metrics: None,
                document_snapshot_id: snap.snapshot_id.clone(),
                draft_snapshot_id: snap.snapshot_id.clone(),
            })
            .await
            .unwrap();
        assert!(store.get_thread(thread_id(1)).await.unwrap().unread);
        assert_eq!(store.turns(&thread_id(1)).len(), 1);

        // Dismissals suppress matching findings via quote_sha256_of.
        let quote = "Harbor rain tapped the glass.";
        store
            .create_dismissal(NewDismissal {
                id: dismissal_id(1),
                document_id: item_id(1),
                agent: BackgroundAgent::Clarity,
                quote: quote.to_owned(),
                quote_sha256: quote_sha256_of(quote),
            })
            .await
            .unwrap();
        let kept = store
            .replace_document_findings(FindingsUpdate {
                document_id: item_id(1),
                replaced_agents: vec![BackgroundAgent::Clarity],
                replaced_passage_hashes: None,
                active_passage_hashes: None,
                findings: vec![FindingWithAudit {
                    finding: Finding {
                        id: finding_id(1),
                        document_id: item_id(1),
                        agent: BackgroundAgent::Clarity,
                        category: BackgroundAgent::Clarity.category(),
                        confidence: 0.8,
                        note: "Clarify image.".to_owned(),
                        passages: vec![FindingPassage {
                            document_id: item_id(1),
                            content_hash: "p1".to_owned(),
                            block_kind: BlockKind::Paragraph,
                            quote: quote.to_owned(),
                            snapshot_id: snap.snapshot_id,
                        }],
                        what_it_read: wir.clone(),
                        created_at: String::new(),
                    },
                    audit: AuditRecord {
                        what_it_read: wir,
                        prompt_digest: None,
                        outcome: AuditOutcome::Completed,
                        error_code: None,
                        started_at: "2026-12-09T00:00:00Z".to_owned(),
                        completed_at: Some("2026-12-09T00:00:01Z".to_owned()),
                        metrics: None,
                    },
                    acted_recorded: false,
                }],
                snapshots: vec![],
            })
            .await
            .unwrap();
        assert!(kept.is_empty());

        // Async hook seam and fault injection on FakeAgentStore.
        let hook_hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hook_hits);
        store.set_hook(
            Operation::ListDismissals,
            Arc::new(move || {
                let hits = Arc::clone(&hits_clone);
                Box::pin(async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            }),
        );
        store.fail_next(Operation::ListDismissals, StoreError::NotFound);
        assert!(matches!(
            store.list_dismissals(item_id(1)).await,
            Err(StoreError::NotFound)
        ));
        assert_eq!(store.list_dismissals(item_id(1)).await.unwrap().len(), 1);
        assert_eq!(hook_hits.load(Ordering::SeqCst), 2);
    }
}
