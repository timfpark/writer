//! The filesystem backend of ADR 0006 and ADR 0014: the workspace as
//! directories and `.md` files under `<data>/workspace/`, with workspace
//! metadata in `.writer/` and agent conversations/snapshots in
//! `.writer/agent/`.

mod activity;
mod agent;
mod disk;
#[cfg(test)]
mod faults;
mod history;
mod index;
mod names;
mod reconcile;
mod state;
#[cfg(test)]
mod tests;

use std::fmt;
use std::fs::{self, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::{RwLock, Semaphore};
use writer_domain::{
    AbStats, ActivityDump, ActivityRecord, AgentSettings, AgentStateDump, ArtifactEntryId,
    ArtifactEntryRef, ArtifactKind, ArtifactOverlays, ArtifactOverride, ArtifactSlice,
    ArtifactSuppression, AuditRecord, BookScopeChange, CommitDocument, CommitId, CommitListQuery,
    CommitMessage, CommitRecord, CommitStats, CreatedDismissal, CreatedThread, DailyActivity,
    Dismissal, DismissalId, Document, DocumentContent, DocumentFindings, Finding,
    FindingFallbackPrompts, FindingId, FindingsUpdate, HistoryDump, Item, ItemId, ItemKind,
    Language, LocalDate, Markdown, NewAbOutcome, NewDismissal, NewItem, NewThread, NewTurn,
    OpenThreadState, Page, PageQuery, Placement, RecordedActivity, RestoreOutcome,
    ReviewedPassageHash, Revision, SnapshotId, SuggestionOutcome, TextSnapshot, Thread, ThreadId,
    ThreadListQuery, ThreadSummary, Title, Turn, TurnAudit, TurnCompletion, TurnId,
    WorkspaceHistoryStatus, WorkspaceImportItem, WorkspaceItem, book_root_map,
};

use self::agent::{AgentState, open_agent, open_agent_read_only};
use self::disk::Disk;
use self::history::FileHashCache;
use self::index::LoadError;
use self::state::{DeletedItems, Lookup, MovedItems, State};
use writer_storage::{
    AgentStore, Cause, Created, Operation, StoreError, StoreFuture, WorkspaceStore,
};

/// Blocking tasks the backend runs at once.
const PERMITS: usize = 4;

/// The filesystem backend. Cloning shares one store; the data folder stays
/// locked until the last clone and its running tasks are gone.
#[derive(Clone)]
pub struct FilesystemStore {
    state: Arc<RwLock<State>>,
    agent: Arc<RwLock<AgentState>>,
    permits: Arc<Semaphore>,
    data: Arc<PathBuf>,
    read_only: bool,
}

/// Why a data folder cannot be opened. Each names the folder or file
/// involved, never a path inside the workspace.
#[derive(Debug)]
pub enum OpenError {
    /// The folder cannot be created, read, recovered, or written.
    Io { path: PathBuf, kind: io::ErrorKind },
    /// Another process owns the folder.
    Locked { path: PathBuf },
    /// The index was written by a newer Writer.
    NewerIndex { path: PathBuf, format: u64 },
    /// The index is not valid; it is left as it is.
    InvalidIndex { path: PathBuf },
    /// The index records an unfinished structural change and cannot be opened
    /// read-only without first recovering it.
    PendingRecovery { path: PathBuf },
    /// The blocking task that opens the store stopped unexpectedly.
    Task,
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, kind } => {
                write!(
                    f,
                    "cannot create, read, or recover the data folder {}: {kind}",
                    path.display()
                )
            }
            Self::Locked { path } => write!(
                f,
                "another Writer process is using the data folder {}",
                path.display()
            ),
            Self::NewerIndex { path, format } => write!(
                f,
                "{} has format {format}, which this version of Writer cannot read",
                path.display()
            ),
            Self::InvalidIndex { path } => write!(
                f,
                "{} is not a valid workspace index; move it aside to rebuild it",
                path.display()
            ),
            Self::PendingRecovery { path } => write!(
                f,
                "{} has an unfinished structural change; start Writer once to finish recovery before copying",
                path.display()
            ),
            Self::Task => f.write_str("the task opening the data folder stopped unexpectedly"),
        }
    }
}

impl std::error::Error for OpenError {}

impl FilesystemStore {
    /// Opens the workspace in `data_dir`, creating the folder on first use,
    /// locking it for this process, settling any interrupted change, and
    /// reconciling the index with the directories.
    pub async fn open(data_dir: impl Into<PathBuf>) -> Result<Self, OpenError> {
        Self::open_disk(Disk::new(data_dir.into())).await
    }

    /// Opens an existing workspace strictly read-only without creating files,
    /// running startup recovery, or rewriting indexes. Used by `copy` so the
    /// source folder is never modified.
    pub async fn open_read_only(data_dir: impl Into<PathBuf>) -> Result<Self, OpenError> {
        let disk = Disk::new(data_dir.into());
        let data = disk.data.clone();
        let (state, agent) = tokio::task::spawn_blocking(move || open_read_only_blocking(disk))
            .await
            .map_err(|_| OpenError::Task)??;
        Ok(Self {
            state: Arc::new(RwLock::new(state)),
            agent: Arc::new(RwLock::new(agent)),
            permits: Arc::new(Semaphore::new(PERMITS)),
            data: Arc::new(data),
            read_only: true,
        })
    }

    async fn open_disk(disk: Disk) -> Result<Self, OpenError> {
        let data = disk.data.clone();
        let (state, agent) = tokio::task::spawn_blocking(move || open_blocking(disk))
            .await
            .map_err(|_| OpenError::Task)??;
        Ok(Self {
            state: Arc::new(RwLock::new(state)),
            agent: Arc::new(RwLock::new(agent)),
            permits: Arc::new(Semaphore::new(PERMITS)),
            data: Arc::new(data),
            read_only: false,
        })
    }

    #[cfg(test)]
    async fn open_with_faults(
        data_dir: &Path,
        faults: Arc<faults::Faults>,
    ) -> Result<Self, OpenError> {
        let mut disk = Disk::new(data_dir.to_owned());
        disk.faults = faults;
        Self::open_disk(disk).await
    }

    /// The data folder the store was opened in.
    pub fn data_dir(&self) -> &Path {
        &self.data
    }

    /// The workspace root directory inside `data_dir` (`<data_dir>/workspace`).
    pub fn workspace_path(data_dir: &Path) -> PathBuf {
        data_dir.join(disk::WORKSPACE_DIR)
    }

    /// Returns `true` when `data_dir` contains a filesystem workspace directory
    /// suitable as a `copy` source.
    pub fn source_exists(data_dir: &Path) -> bool {
        Self::workspace_path(data_dir).is_dir()
    }

    /// Returns `true` when the workspace path inside `data_dir` already exists.
    pub fn destination_exists(data_dir: &Path) -> bool {
        Self::workspace_path(data_dir).exists()
    }

    /// Removes the `<data_dir>/workspace` directory created during a failed
    /// `copy` operation, and removes `data_dir` itself if it did not exist
    /// beforehand and is now empty.
    pub fn cleanup_partial_destination(data_dir: &Path, dir_existed: bool) -> io::Result<()> {
        let workspace_dir = Self::workspace_path(data_dir);
        if workspace_dir.exists() {
            fs::remove_dir_all(&workspace_dir)?;
        }
        if !dir_existed {
            let _ = fs::remove_dir(data_dir);
        }
        Ok(())
    }

    /// Runs `f` under the exclusive workspace lock in one blocking task that
    /// owns the guard and a permit, so a dropped request cannot release the
    /// lock or skip the document-deletion hook while its I/O runs.
    ///
    /// Lock order across all store methods is strictly `state -> permit -> agent`,
    /// so acquiring `agent.blocking_write()` inside this task cannot deadlock
    /// with `agent_exclusive` or `agent_shared`.
    async fn exclusive<R: Send + 'static>(
        &self,
        operation: Operation,
        id: Option<&ItemId>,
        f: impl FnOnce(&mut State) -> Result<R, StoreError> + Send + 'static,
    ) -> Result<R, StoreError> {
        if self.read_only {
            return Err(StoreError::io(
                operation,
                id.map(ItemId::as_str),
                &io::Error::from(io::ErrorKind::PermissionDenied),
            ));
        }
        let mut guard = self.state.clone().write_owned().await;
        let permit = self.permits.clone().acquire_owned().await;
        let agent = self.agent.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let result = f(&mut guard);
            let deleted = guard.take_deleted();
            let moved = guard.take_moved();
            if !deleted.is_empty() || !moved.is_empty() {
                let mut agent_guard = agent.blocking_write();
                if !deleted.is_empty()
                    && let Err(error) =
                        agent_guard.on_documents_deleted(&deleted.documents, &deleted.book_roots)
                {
                    tracing::warn!(%error, "failed to propagate document deletion to agent store");
                    // Retain the pending deletions so the next exclusive operation retries them.
                    guard.deleted.extend(deleted);
                }
                if !moved.is_empty()
                    && let Err(error) =
                        agent_guard.on_items_moved(&moved.changes, &moved.retired_book_roots)
                {
                    tracing::warn!(%error, "failed to propagate book-root move to agent store");
                    guard.moved.extend(moved);
                }
            }
            result
        })
        .await
        .map_err(|_| StoreError::internal(operation, id.map(ItemId::as_str), Cause::Task))?
    }

    async fn shared<R: Send + 'static>(
        &self,
        operation: Operation,
        id: Option<&ItemId>,
        f: impl FnOnce(&State) -> R + Send + 'static,
    ) -> Result<R, StoreError> {
        let guard = self.state.clone().read_owned().await;
        let permit = self.permits.clone().acquire_owned().await;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            f(&guard)
        })
        .await
        .map_err(|_| StoreError::internal(operation, id.map(ItemId::as_str), Cause::Task))
    }

    async fn agent_exclusive<R: Send + 'static>(
        &self,
        operation: Operation,
        id: Option<&str>,
        f: impl FnOnce(&mut AgentState) -> Result<R, StoreError> + Send + 'static,
    ) -> Result<R, StoreError> {
        if self.read_only {
            return Err(StoreError::io(
                operation,
                id,
                &io::Error::from(io::ErrorKind::PermissionDenied),
            ));
        }
        let permit = self.permits.clone().acquire_owned().await;
        let mut guard = self.agent.clone().write_owned().await;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            f(&mut guard)
        })
        .await
        .unwrap_or_else(|_| Err(StoreError::internal(operation, id, Cause::Task)))
    }

    async fn agent_shared<R: Send + 'static>(
        &self,
        operation: Operation,
        id: Option<&str>,
        f: impl FnOnce(&AgentState) -> Result<R, StoreError> + Send + 'static,
    ) -> Result<R, StoreError> {
        let permit = self.permits.clone().acquire_owned().await;
        let guard = self.agent.clone().read_owned().await;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            f(&guard)
        })
        .await
        .unwrap_or_else(|_| Err(StoreError::internal(operation, id, Cause::Task)))
    }

    /// Answers a read under the shared lock, or, when the indexed entry is
    /// missing, reconciles under the exclusive lock and answers again; the
    /// shared lock cannot be upgraded in place.
    async fn read<R: Send + 'static>(
        &self,
        operation: Operation,
        id: &ItemId,
        f: impl Fn(&State, &ItemId) -> Lookup<R> + Clone + Send + 'static,
    ) -> Result<R, StoreError> {
        let first = {
            let (id, f) = (id.clone(), f.clone());
            self.shared(operation, Some(&id.clone()), move |state| f(state, &id))
                .await?
        };
        if let Lookup::Found(result) = first {
            return result;
        }
        let owned = id.clone();
        if self.read_only {
            let mut guard = self.state.clone().write_owned().await;
            let permit = self.permits.clone().acquire_owned().await;
            return tokio::task::spawn_blocking(move || {
                let _permit = permit;
                guard.reconcile_in_memory(operation)?;
                match f(&guard, &owned) {
                    Lookup::Found(result) => result,
                    Lookup::Stale => Err(StoreError::NotFound),
                }
            })
            .await
            .map_err(|_| StoreError::internal(operation, Some(id.as_str()), Cause::Task))?;
        }
        self.exclusive(operation, Some(id), move |state| {
            state.reconcile(operation)?;
            match f(state, &owned) {
                Lookup::Found(result) => result,
                Lookup::Stale => Err(StoreError::NotFound),
            }
        })
        .await
    }
}

fn open_read_only_blocking(disk: Disk) -> Result<(State, AgentState), OpenError> {
    let failed = |path: &Path| {
        let path = path.to_owned();
        move |error: io::Error| OpenError::Io {
            path,
            kind: error.kind(),
        }
    };
    if !disk.root.is_dir() {
        return Err(OpenError::Io {
            path: disk.root,
            kind: io::ErrorKind::NotFound,
        });
    }
    let lock = if disk.lock.is_file() {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&disk.lock)
            .map_err(failed(&disk.lock))?;
        match file.try_lock() {
            Ok(()) => Some(file),
            Err(TryLockError::WouldBlock) => return Err(OpenError::Locked { path: disk.data }),
            Err(TryLockError::Error(error)) => return Err(failed(&disk.lock)(error)),
        }
    } else {
        None
    };

    let mut index = match index::load(&disk.index) {
        Ok(Some(loaded)) => {
            if loaded.pending.is_some() {
                return Err(OpenError::PendingRecovery { path: disk.index });
            }
            loaded.index
        }
        Ok(None) => state::empty(),
        Err(LoadError::Io(error)) => return Err(failed(&disk.index)(error)),
        Err(LoadError::Newer(format)) => {
            return Err(OpenError::NewerIndex {
                path: disk.index,
                format,
            });
        }
        Err(LoadError::Invalid) => return Err(OpenError::InvalidIndex { path: disk.index }),
    };

    let activity_state = match activity::load(&disk.activity, &disk.activity_log, false) {
        Ok(loaded) => loaded,
        Err(activity::LoadError::Io(path, error)) => return Err(failed(&path)(error)),
        Err(activity::LoadError::Newer(path, format)) => {
            return Err(OpenError::NewerIndex { path, format });
        }
        Err(activity::LoadError::Invalid(path)) => {
            return Err(OpenError::InvalidIndex { path });
        }
    };

    let data = disk.data.clone();
    reconcile::reconcile(&disk.root, &mut index).map_err(|_| OpenError::Io {
        path: data.clone(),
        kind: io::ErrorKind::Other,
    })?;

    let agent_disk = disk.clone();
    let state = State {
        disk,
        index,
        activity: activity_state,
        pending: None,
        hash_cache: FileHashCache::default(),
        deleted: DeletedItems::default(),
        moved: MovedItems::default(),
        _lock: lock,
    };
    let agent = open_agent_read_only(agent_disk)?;
    Ok((state, agent))
}

fn open_blocking(disk: Disk) -> Result<(State, AgentState), OpenError> {
    let failed = |path: &Path| {
        let path = path.to_owned();
        move |error: io::Error| OpenError::Io {
            path,
            kind: error.kind(),
        }
    };
    for dir in [&disk.root, &disk.meta, &disk.tmp, &disk.trash] {
        fs::create_dir_all(dir).map_err(failed(&disk.data))?;
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&disk.lock)
        .map_err(failed(&disk.lock))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Err(OpenError::Locked { path: disk.data }),
        Err(TryLockError::Error(error)) => return Err(failed(&disk.lock)(error)),
    }

    let (mut index, pending, mut dirty) = match index::load(&disk.index) {
        Ok(Some(loaded)) => (loaded.index, loaded.pending, loaded.trimmed),
        Ok(None) => (state::empty(), None, true),
        Err(LoadError::Io(error)) => return Err(failed(&disk.index)(error)),
        Err(LoadError::Newer(format)) => {
            return Err(OpenError::NewerIndex {
                path: disk.index,
                format,
            });
        }
        Err(LoadError::Invalid) => return Err(OpenError::InvalidIndex { path: disk.index }),
    };
    let mut recovered_deleted = DeletedItems::default();
    if let Some(pending) = pending {
        recovered_deleted =
            state::recover(&disk, &mut index, pending).map_err(failed(&disk.data))?;
        dirty = true;
    }
    disk::empty_dir(&disk.tmp).map_err(failed(&disk.data))?;
    disk::empty_dir(&disk.trash).map_err(failed(&disk.data))?;

    let activity_state = match activity::load(&disk.activity, &disk.activity_log, true) {
        Ok(loaded) => loaded,
        Err(activity::LoadError::Io(path, error)) => return Err(failed(&path)(error)),
        Err(activity::LoadError::Newer(path, format)) => {
            return Err(OpenError::NewerIndex { path, format });
        }
        Err(activity::LoadError::Invalid(path)) => {
            return Err(OpenError::InvalidIndex { path });
        }
    };

    let agent_disk = disk.clone();
    let mut state = State {
        disk,
        index,
        activity: activity_state,
        pending: None,
        hash_cache: FileHashCache::default(),
        deleted: recovered_deleted,
        moved: MovedItems::default(),
        _lock: Some(lock),
    };
    let data = state.disk.data.clone();
    state
        .reconcile(Operation::Workspace)
        .map_err(|_| OpenError::Io {
            path: data.clone(),
            kind: io::ErrorKind::Other,
        })?;
    if dirty {
        index::save(&state.disk, &state.index, None).map_err(failed(&data))?;
    }
    let mut agent = open_agent(agent_disk)?;
    let deleted = state.take_deleted();
    if !deleted.is_empty()
        && let Err(error) = agent.on_documents_deleted(&deleted.documents, &deleted.book_roots)
    {
        tracing::warn!(%error, "failed to propagate recovered document deletions on startup");
        state.deleted.extend(deleted);
    }
    let current_book_roots = book_root_map(&state.index.items());
    let active_top_level = state.top_level_ids();
    if let Err(error) = agent.reconcile_artifact_book_roots(&current_book_roots, &active_top_level)
    {
        tracing::warn!(%error, "failed to reconcile artifact book roots on startup");
    }
    Ok((state, agent))
}

impl WorkspaceStore for FilesystemStore {
    fn workspace(&self) -> StoreFuture<'_, Vec<WorkspaceItem>> {
        if self.read_only {
            return Box::pin(async move {
                let mut guard = self.state.clone().write_owned().await;
                let permit = self.permits.clone().acquire_owned().await;
                tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    guard.reconcile_in_memory(Operation::Workspace)?;
                    Ok(guard.index.items())
                })
                .await
                .map_err(|_| StoreError::internal(Operation::Workspace, None, Cause::Task))?
            });
        }
        Box::pin(self.exclusive(Operation::Workspace, None, State::workspace))
    }

    fn item(&self, id: ItemId, kind: ItemKind) -> StoreFuture<'_, Item> {
        Box::pin(async move {
            self.read(Operation::Item, &id, move |state, id| {
                state.item(id, kind, Operation::Item)
            })
            .await
        })
    }

    fn content(&self, id: ItemId) -> StoreFuture<'_, DocumentContent> {
        Box::pin(async move { self.read(Operation::Content, &id, State::content).await })
    }

    fn create(&self, item: NewItem) -> StoreFuture<'_, Created> {
        Box::pin(async move {
            let id = item.id().clone();
            self.exclusive(Operation::Create, Some(&id), move |state| {
                state.create(&item)
            })
            .await
        })
    }

    fn rename(&self, id: ItemId, kind: ItemKind, title: Title) -> StoreFuture<'_, Item> {
        Box::pin(async move {
            let owned = id.clone();
            self.exclusive(Operation::Rename, Some(&id), move |state| {
                state.rename(&owned, kind, title)
            })
            .await
        })
    }

    fn place(&self, id: ItemId, kind: ItemKind, to: Placement) -> StoreFuture<'_, Item> {
        Box::pin(async move {
            let owned = id.clone();
            self.exclusive(Operation::Place, Some(&id), move |state| {
                state.place(&owned, kind, &to)
            })
            .await
        })
    }

    fn replace_content(
        &self,
        id: ItemId,
        markdown: Markdown,
        base: Revision,
    ) -> StoreFuture<'_, Document> {
        Box::pin(async move {
            let owned = id.clone();
            self.exclusive(Operation::ReplaceContent, Some(&id), move |state| {
                state.replace_content(&owned, &markdown, &base)
            })
            .await
        })
    }

    fn replace_language(&self, id: ItemId, language: Language) -> StoreFuture<'_, Document> {
        Box::pin(async move {
            let owned = id.clone();
            self.exclusive(Operation::ReplaceLanguage, Some(&id), move |state| {
                state.replace_language(&owned, language)
            })
            .await
        })
    }

    fn delete(&self, id: ItemId, kind: ItemKind) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            let owned = id.clone();
            self.exclusive(Operation::Delete, Some(&id), move |state| {
                state.delete(&owned, kind)
            })
            .await
        })
    }

    fn import_workspace(&self, items: Vec<WorkspaceImportItem>) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            self.exclusive(Operation::ImportWorkspace, None, move |state| {
                state.import_workspace(&items)
            })
            .await
        })
    }

    fn workspace_with_history(
        &self,
    ) -> StoreFuture<'_, (Vec<WorkspaceItem>, WorkspaceHistoryStatus)> {
        if self.read_only {
            return Box::pin(async move {
                let mut guard = self.state.clone().write_owned().await;
                let permit = self.permits.clone().acquire_owned().await;
                tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    history::workspace_with_history(&mut guard, true)
                })
                .await
                .map_err(|_| {
                    StoreError::internal(Operation::WorkspaceWithHistory, None, Cause::Task)
                })?
            });
        }
        Box::pin(
            self.exclusive(Operation::WorkspaceWithHistory, None, |state| {
                history::workspace_with_history(state, false)
            }),
        )
    }

    fn create_commit(&self, message: Option<CommitMessage>) -> StoreFuture<'_, CommitRecord> {
        Box::pin(async move {
            self.exclusive(Operation::CreateCommit, None, move |state| {
                history::create_commit(state, message)
            })
            .await
        })
    }

    fn create_snapshot(&self) -> StoreFuture<'_, Option<CommitRecord>> {
        Box::pin(async move {
            self.exclusive(Operation::CreateSnapshot, None, history::create_snapshot)
                .await
        })
    }

    fn list_commits(&self, query: CommitListQuery) -> StoreFuture<'_, Page<CommitRecord>> {
        Box::pin(async move {
            self.shared(Operation::ListCommits, None, move |state| {
                history::list_commits(&state.disk, query)
            })
            .await?
        })
    }

    fn commit(&self, id: CommitId) -> StoreFuture<'_, CommitRecord> {
        Box::pin(async move {
            self.shared(Operation::GetCommit, None, move |state| {
                history::get_commit(&state.disk, &id)
            })
            .await?
        })
    }

    fn commit_tree(&self, id: CommitId) -> StoreFuture<'_, Vec<WorkspaceItem>> {
        Box::pin(async move {
            self.shared(Operation::GetCommitTree, None, move |state| {
                history::get_commit_tree(&state.disk, &id)
            })
            .await?
        })
    }

    fn commit_document(
        &self,
        commit_id: CommitId,
        doc_id: ItemId,
    ) -> StoreFuture<'_, CommitDocument> {
        Box::pin(async move {
            let doc_id_clone = doc_id.clone();
            self.shared(Operation::GetCommitDocument, Some(&doc_id), move |state| {
                history::get_commit_document(&state.disk, &commit_id, &doc_id_clone)
            })
            .await?
        })
    }

    fn commit_stats(&self, id: CommitId) -> StoreFuture<'_, CommitStats> {
        Box::pin(async move {
            self.shared(Operation::GetCommitStats, None, move |state| {
                history::get_commit_stats(&state.disk, &id)
            })
            .await?
        })
    }

    fn progress(
        &self,
        query: writer_domain::ProgressQuery,
    ) -> StoreFuture<'_, writer_domain::ProgressReport> {
        Box::pin(async move {
            let item_id = query.item_id.clone();
            let require_fresh = !self.read_only;
            let first = self
                .shared(Operation::GetProgress, item_id.as_ref(), {
                    let query = query.clone();
                    move |state| history::get_progress(state, query, require_fresh)
                })
                .await??;
            match first {
                history::ProgressLookup::Ready(report) => Ok(report),
                history::ProgressLookup::NeedsRecompute => {
                    self.exclusive(Operation::GetProgress, None, |state| {
                        history::recompute_missing_stats(&state.disk, Operation::GetProgress)
                    })
                    .await?;
                    let retry = self
                        .shared(Operation::GetProgress, item_id.as_ref(), move |state| {
                            history::get_progress(state, query, false)
                        })
                        .await??;
                    match retry {
                        history::ProgressLookup::Ready(report) => Ok(report),
                        history::ProgressLookup::NeedsRecompute => unreachable!(),
                    }
                }
            }
        })
    }

    fn restore_commit(
        &self,
        commit_id: CommitId,
        item_id: Option<ItemId>,
    ) -> StoreFuture<'_, RestoreOutcome> {
        Box::pin(async move {
            let id_ref = item_id.clone();
            self.exclusive(Operation::RestoreCommit, id_ref.as_ref(), move |state| {
                history::restore_commit(state, &commit_id, item_id.as_ref())
            })
            .await
        })
    }

    fn export_history(&self) -> StoreFuture<'_, HistoryDump> {
        Box::pin(async move {
            self.shared(Operation::ExportHistory, None, |state| {
                history::export_history(&state.disk)
            })
            .await?
        })
    }

    fn import_history(&self, dump: HistoryDump) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            self.exclusive(Operation::ImportHistory, None, move |state| {
                history::import_history(state, dump)
            })
            .await
        })
    }

    fn record_activity(&self, record: ActivityRecord) -> StoreFuture<'_, RecordedActivity> {
        Box::pin(async move {
            let doc_id = record.document_id.clone();
            self.exclusive(Operation::RecordActivity, Some(&doc_id), move |state| {
                state.record_activity(record)
            })
            .await
        })
    }

    fn daily_activity(&self, date: LocalDate) -> StoreFuture<'_, DailyActivity> {
        Box::pin(async move {
            self.shared(Operation::DailyActivity, None, move |state| {
                state.daily_activity(&date)
            })
            .await
        })
    }

    fn export_activity(&self) -> StoreFuture<'_, ActivityDump> {
        Box::pin(async move {
            self.shared(Operation::ExportActivity, None, |state| {
                state.export_activity()
            })
            .await
        })
    }

    fn import_activity(&self, dump: ActivityDump) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            self.exclusive(Operation::ImportActivity, None, move |state| {
                state.import_activity(dump)
            })
            .await
        })
    }
}

impl AgentStore for FilesystemStore {
    fn put_snapshot(&self, content: Markdown) -> StoreFuture<'_, TextSnapshot> {
        Box::pin(async move {
            self.agent_exclusive(Operation::PutSnapshot, None, move |agent| {
                agent.put_snapshot(content)
            })
            .await
        })
    }

    fn get_snapshot(&self, id: &SnapshotId) -> StoreFuture<'_, TextSnapshot> {
        let owned = id.clone();
        Box::pin(async move {
            let id_str = owned.as_str().to_owned();
            self.agent_shared(Operation::GetSnapshot, Some(&id_str), move |agent| {
                agent.get_snapshot(&owned)
            })
            .await
        })
    }

    fn list_threads(&self, query: ThreadListQuery) -> StoreFuture<'_, Page<ThreadSummary>> {
        Box::pin(async move {
            self.agent_shared(Operation::ListThreads, None, move |agent| {
                agent.list_threads(query)
            })
            .await
        })
    }

    fn create_thread(&self, thread: NewThread) -> StoreFuture<'_, CreatedThread> {
        Box::pin(async move {
            let id_str = thread.id.as_str().to_owned();
            self.agent_exclusive(Operation::CreateThread, Some(&id_str), move |agent| {
                agent.create_thread(thread)
            })
            .await
        })
    }

    fn get_thread(&self, id: ThreadId) -> StoreFuture<'_, Thread> {
        Box::pin(async move {
            let id_str = id.as_str().to_owned();
            self.agent_shared(Operation::GetThread, Some(&id_str), move |agent| {
                agent.get_thread(&id)
            })
            .await
        })
    }

    fn list_turns(&self, id: ThreadId, page: PageQuery) -> StoreFuture<'_, Page<Turn>> {
        Box::pin(async move {
            let id_str = id.as_str().to_owned();
            self.agent_shared(Operation::ListTurns, Some(&id_str), move |agent| {
                agent.list_turns(&id, page)
            })
            .await
        })
    }

    fn begin_turn(&self, turn: NewTurn) -> StoreFuture<'_, Turn> {
        Box::pin(async move {
            let id_str = turn.thread_id.as_str().to_owned();
            self.agent_exclusive(Operation::BeginTurn, Some(&id_str), move |agent| {
                agent.begin_turn(turn)
            })
            .await
        })
    }

    fn finish_turn(&self, update: TurnCompletion) -> StoreFuture<'_, Turn> {
        Box::pin(async move {
            let id_str = update.thread_id.as_str().to_owned();
            self.agent_exclusive(Operation::FinishTurn, Some(&id_str), move |agent| {
                agent.finish_turn(update)
            })
            .await
        })
    }

    fn mark_thread_read(&self, id: ThreadId, read: bool) -> StoreFuture<'_, Thread> {
        Box::pin(async move {
            let id_str = id.as_str().to_owned();
            self.agent_exclusive(Operation::MarkThreadRead, Some(&id_str), move |agent| {
                agent.mark_thread_read(&id, read)
            })
            .await
        })
    }

    fn thread_audit(&self, id: ThreadId) -> StoreFuture<'_, Vec<TurnAudit>> {
        Box::pin(async move {
            let id_str = id.as_str().to_owned();
            self.agent_shared(Operation::ThreadAudit, Some(&id_str), move |agent| {
                agent.thread_audit(&id)
            })
            .await
        })
    }

    fn delete_thread(&self, id: ThreadId) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            let id_str = id.as_str().to_owned();
            self.agent_exclusive(Operation::DeleteThread, Some(&id_str), move |agent| {
                agent.delete_thread(&id)
            })
            .await
        })
    }

    fn list_document_findings(&self, document_id: ItemId) -> StoreFuture<'_, DocumentFindings> {
        Box::pin(async move {
            let id_str = document_id.as_str().to_owned();
            self.agent_shared(
                Operation::ListDocumentFindings,
                Some(&id_str),
                move |agent| agent.list_document_findings(&document_id),
            )
            .await
        })
    }

    fn replace_document_findings(&self, update: FindingsUpdate) -> StoreFuture<'_, Vec<Finding>> {
        Box::pin(async move {
            let id_str = update.document_id.as_str().to_owned();
            self.agent_exclusive(
                Operation::ReplaceDocumentFindings,
                Some(&id_str),
                move |agent| agent.replace_document_findings(update),
            )
            .await
        })
    }

    fn finding_audit(&self, id: FindingId) -> StoreFuture<'_, AuditRecord> {
        Box::pin(async move {
            let id_str = id.as_str().to_owned();
            self.agent_shared(Operation::FindingAudit, Some(&id_str), move |agent| {
                agent.finding_audit(&id)
            })
            .await
        })
    }

    fn delete_finding(&self, id: FindingId) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            let id_str = id.as_str().to_owned();
            self.agent_exclusive(Operation::DeleteFinding, Some(&id_str), move |agent| {
                agent.delete_finding(&id)
            })
            .await
        })
    }

    fn list_dismissals(&self, document_id: ItemId) -> StoreFuture<'_, Vec<Dismissal>> {
        Box::pin(async move {
            let id_str = document_id.as_str().to_owned();
            self.agent_shared(Operation::ListDismissals, Some(&id_str), move |agent| {
                agent.list_dismissals(&document_id)
            })
            .await
        })
    }

    fn create_dismissal(&self, dismissal: NewDismissal) -> StoreFuture<'_, CreatedDismissal> {
        Box::pin(async move {
            let id_str = dismissal.document_id.as_str().to_owned();
            self.agent_exclusive(Operation::CreateDismissal, Some(&id_str), move |agent| {
                agent.create_dismissal(dismissal)
            })
            .await
        })
    }

    fn delete_dismissal(&self, document_id: ItemId, id: DismissalId) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            let id_str = id.as_str().to_owned();
            self.agent_exclusive(Operation::DeleteDismissal, Some(&id_str), move |agent| {
                agent.delete_dismissal(&document_id, &id)
            })
            .await
        })
    }

    fn reviewed_hashes(&self, document_id: ItemId) -> StoreFuture<'_, Vec<ReviewedPassageHash>> {
        Box::pin(async move {
            let id_str = document_id.as_str().to_owned();
            self.agent_shared(Operation::ReviewedHashes, Some(&id_str), move |agent| {
                agent.reviewed_hashes(&document_id)
            })
            .await
        })
    }

    fn record_reviewed_hashes(
        &self,
        document_id: ItemId,
        hashes: Vec<ReviewedPassageHash>,
        active_passage_hashes: Option<Vec<String>>,
    ) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            let id_str = document_id.as_str().to_owned();
            self.agent_exclusive(
                Operation::RecordReviewedHashes,
                Some(&id_str),
                move |agent| {
                    agent.record_reviewed_hashes(&document_id, hashes, active_passage_hashes)
                },
            )
            .await
        })
    }

    fn get_settings(&self) -> StoreFuture<'_, AgentSettings> {
        Box::pin(async move {
            self.agent_shared(Operation::GetSettings, None, |agent| {
                Ok(agent.get_settings())
            })
            .await
        })
    }

    fn replace_settings(&self, settings: AgentSettings) -> StoreFuture<'_, AgentSettings> {
        Box::pin(async move {
            self.agent_exclusive(Operation::ReplaceSettings, None, move |agent| {
                agent.replace_settings(settings)
            })
            .await
        })
    }

    fn get_ab_stats(&self) -> StoreFuture<'_, AbStats> {
        Box::pin(async move {
            self.agent_shared(
                Operation::GetAbStats,
                None,
                |agent| Ok(agent.get_ab_stats()),
            )
            .await
        })
    }

    fn record_ab_outcome(&self, outcome: NewAbOutcome) -> StoreFuture<'_, AbStats> {
        Box::pin(async move {
            self.agent_exclusive(Operation::RecordAbOutcome, None, move |agent| {
                agent.record_ab_outcome(outcome)
            })
            .await
        })
    }

    fn record_finding_acted(
        &self,
        finding_id: FindingId,
        fallback_prompts: FindingFallbackPrompts,
    ) -> StoreFuture<'_, AbStats> {
        Box::pin(async move {
            let id_str = finding_id.as_str().to_owned();
            self.agent_exclusive(Operation::RecordFindingActed, Some(&id_str), move |agent| {
                agent.record_finding_acted(&finding_id, &fallback_prompts)
            })
            .await
        })
    }

    fn record_turn_suggestion_outcome(
        &self,
        thread_id: ThreadId,
        turn_id: TurnId,
        outcome: SuggestionOutcome,
        fallback_prompt: Option<(String, String)>,
    ) -> StoreFuture<'_, AbStats> {
        Box::pin(async move {
            let id_str = thread_id.as_str().to_owned();
            self.agent_exclusive(
                Operation::RecordTurnSuggestionOutcome,
                Some(&id_str),
                move |agent| {
                    let fb = fallback_prompt
                        .as_ref()
                        .map(|(n, d)| (n.as_str(), d.as_str()));
                    agent.record_turn_suggestion_outcome(&thread_id, &turn_id, outcome, fb)
                },
            )
            .await
        })
    }

    fn list_artifact_book_roots(&self) -> StoreFuture<'_, Vec<ItemId>> {
        Box::pin(async move {
            self.agent_shared(Operation::ListArtifactBookRoots, None, |agent| {
                agent.list_artifact_book_roots()
            })
            .await
        })
    }

    fn list_artifact_slices(
        &self,
        book_root_id: ItemId,
        kind: Option<ArtifactKind>,
    ) -> StoreFuture<'_, Vec<ArtifactSlice>> {
        Box::pin(async move {
            let id_str = book_root_id.as_str().to_owned();
            self.agent_shared(Operation::ListArtifactSlices, Some(&id_str), move |agent| {
                agent.list_artifact_slices(&book_root_id, kind)
            })
            .await
        })
    }

    fn replace_artifact_slice(&self, slice: ArtifactSlice) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            let id_str = slice.document_id.as_str().to_owned();
            self.agent_exclusive(
                Operation::ReplaceArtifactSlice,
                Some(&id_str),
                move |agent| agent.replace_artifact_slice(slice),
            )
            .await
        })
    }

    fn list_artifact_overlays(&self, book_root_id: ItemId) -> StoreFuture<'_, ArtifactOverlays> {
        Box::pin(async move {
            let id_str = book_root_id.as_str().to_owned();
            self.agent_shared(
                Operation::ListArtifactOverlays,
                Some(&id_str),
                move |agent| agent.list_artifact_overlays(&book_root_id),
            )
            .await
        })
    }

    fn resolve_artifact_entry(
        &self,
        entry_id: &ArtifactEntryId,
    ) -> StoreFuture<'_, ArtifactEntryRef> {
        let owned = entry_id.clone();
        Box::pin(async move {
            let id_str = owned.as_str().to_owned();
            self.agent_shared(
                Operation::ResolveArtifactEntry,
                Some(&id_str),
                move |agent| agent.resolve_artifact_entry(&owned),
            )
            .await
        })
    }

    fn replace_artifact_override(&self, entry: ArtifactOverride) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            let id_str = entry.entry_id.as_str().to_owned();
            self.agent_exclusive(
                Operation::ReplaceArtifactOverride,
                Some(&id_str),
                move |agent| agent.replace_artifact_override(entry),
            )
            .await
        })
    }

    fn delete_artifact_override(&self, entry_id: &ArtifactEntryId) -> StoreFuture<'_, ()> {
        let owned = entry_id.clone();
        Box::pin(async move {
            let id_str = owned.as_str().to_owned();
            self.agent_exclusive(
                Operation::DeleteArtifactOverride,
                Some(&id_str),
                move |agent| agent.delete_artifact_override(&owned),
            )
            .await
        })
    }

    fn suppress_artifact_entry(&self, suppression: ArtifactSuppression) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            let id_str = suppression.entry_id.as_str().to_owned();
            self.agent_exclusive(
                Operation::SuppressArtifactEntry,
                Some(&id_str),
                move |agent| agent.suppress_artifact_entry(suppression),
            )
            .await
        })
    }

    fn replace_open_thread_state(&self, state: OpenThreadState) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            let id_str = state.entry_id.as_str().to_owned();
            self.agent_exclusive(
                Operation::ReplaceOpenThreadState,
                Some(&id_str),
                move |agent| agent.replace_open_thread_state(state),
            )
            .await
        })
    }

    fn on_items_moved(
        &self,
        moves: &[BookScopeChange],
        retired_book_roots: &[ItemId],
    ) -> StoreFuture<'_, ()> {
        let moves = moves.to_vec();
        let retired = retired_book_roots.to_vec();
        Box::pin(async move {
            self.agent_exclusive(Operation::OnItemsMoved, None, move |agent| {
                agent.on_items_moved(&moves, &retired)
            })
            .await
        })
    }

    fn on_documents_deleted(
        &self,
        document_ids: &[ItemId],
        deleted_book_roots: &[ItemId],
    ) -> StoreFuture<'_, ()> {
        let docs = document_ids.to_vec();
        let roots = deleted_book_roots.to_vec();
        Box::pin(async move {
            self.agent_exclusive(Operation::OnDocumentsDeleted, None, move |agent| {
                agent.on_documents_deleted(&docs, &roots)
            })
            .await
        })
    }

    fn export_agent_state(&self) -> StoreFuture<'_, AgentStateDump> {
        Box::pin(async move {
            self.agent_shared(Operation::ExportAgentState, None, |agent| {
                agent.export_agent_state()
            })
            .await
        })
    }

    fn import_agent_state(&self, dump: AgentStateDump) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            self.agent_exclusive(Operation::ImportAgentState, None, move |agent| {
                agent.import_agent_state(dump)
            })
            .await
        })
    }
}
