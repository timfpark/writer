//! Filesystem history implementation under `.writer/history/` (ADR 0015),
//! including the stat-keyed content hash cache and two-phase roll-forward
//! `"operation": "restore"` execution and crash recovery.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use writer_domain::{
    BlobHash, CommitCursor, CommitDelta, CommitDocument, CommitId, CommitKind, CommitListQuery,
    CommitMessage, CommitRecord, CommitStats, Conflict, CursorError, HistoryBlobDump,
    HistoryCommitDump, HistoryDump, HistoryTree, HistoryTreeDump, ItemId, ItemKind, MAX_DEPTH,
    MAX_ITEMS, MAX_PROGRESS_COMMITS, Markdown, NewItem, Node, Page, Placement, Position,
    ProgressCommitInput, ProgressGroupBy, ProgressItemMeta, ProgressQuery, ProgressQueryError,
    ProgressReport, ProseCounts, RestoreOutcome, STATS_VERSION, Tree, TreeHash, Violation,
    WorkspaceHistoryStatus, WorkspaceItem, build_progress_report, compute_commit_stats,
    next_commit_timestamp, parse_utc_rfc3339_millis, resolve_page_limit,
};

use super::disk::{self, Disk, FileIdentity, ReadFailure, identity, new_id, sync_dir};
use super::index::{
    self, Index, Pending, PendingRestore, RestorePhase, RetainedFolder, VacateEntry,
};
use super::names;
use super::state::{State, check_bytes, decode};
use writer_storage::history::{
    FlattenedCommitItem, ParsedCommitObject, blob_hash_of, build_tree_objects,
    canonical_commit_json, canonical_tree_json, collect_reachable_objects, collect_tree_membership,
    commit_id_of, decode_commit_stats_json, encode_commit_stats_json, find_item_title_in_tree,
    flatten_commit_tree, parse_canonical_commit_json, parse_canonical_tree_json, tree_hash_of,
};
use writer_storage::{Cause, Operation, StoreError, Unreadable};

// --- Stat-keyed content hash cache (ADR 0015) ---

#[derive(Clone, Debug)]
enum CachedBlobState {
    Hash(BlobHash),
    Unreadable(Unreadable),
}

#[derive(Clone, Debug)]
struct CachedFileEntry {
    identity: FileIdentity,
    len: u64,
    mtime: Option<SystemTime>,
    observed_at: SystemTime,
    state: CachedBlobState,
}

#[derive(Default)]
pub(crate) struct FileHashCache {
    entries: HashMap<ItemId, CachedFileEntry>,
}

impl FileHashCache {
    pub fn record_hash_for_path(&mut self, id: &ItemId, path: &Path, hash: BlobHash) {
        if let Ok(meta) = fs::symlink_metadata(path)
            && meta.is_file()
        {
            self.entries.insert(
                id.clone(),
                CachedFileEntry {
                    identity: identity(&meta),
                    len: meta.len(),
                    mtime: meta.modified().ok(),
                    observed_at: SystemTime::now(),
                    state: CachedBlobState::Hash(hash),
                },
            );
        }
    }

    pub fn remove(&mut self, id: &ItemId) {
        self.entries.remove(id);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn retain_ids(&mut self, active: &BTreeSet<ItemId>) {
        self.entries.retain(|id, _| active.contains(id));
    }

    /// Returns cached hash/unreadable state if `(identity, len, mtime)` matches
    /// and `mtime` is strictly older than `observed_at` (Git's racy-clean rule).
    fn lookup(&self, id: &ItemId, meta: &fs::Metadata) -> Option<&CachedBlobState> {
        let cached = self.entries.get(id)?;
        let mtime = meta.modified().ok()?;
        if cached.identity == identity(meta)
            && cached.len == meta.len()
            && cached.mtime == Some(mtime)
            && mtime < cached.observed_at
        {
            Some(&cached.state)
        } else {
            None
        }
    }

    fn insert_state(&mut self, id: &ItemId, meta: &fs::Metadata, state: CachedBlobState) {
        self.entries.insert(
            id.clone(),
            CachedFileEntry {
                identity: identity(meta),
                len: meta.len(),
                mtime: meta.modified().ok(),
                observed_at: SystemTime::now(),
                state,
            },
        );
    }
}

// --- `.writer/history/` layout helpers ---

fn head_path(disk: &Disk) -> PathBuf {
    disk.history.join("head")
}

fn blob_path(disk: &Disk, hash: &BlobHash) -> PathBuf {
    let (prefix, rest) = hash.shard();
    disk.history.join("blobs").join(prefix).join(rest)
}

fn tree_path(disk: &Disk, hash: &TreeHash) -> PathBuf {
    let (prefix, rest) = hash.shard();
    disk.history.join("trees").join(prefix).join(rest)
}

fn commit_path(disk: &Disk, id: &CommitId) -> PathBuf {
    let (prefix, rest) = id.shard();
    disk.history.join("commits").join(prefix).join(rest)
}

fn stats_path(disk: &Disk, id: &CommitId) -> PathBuf {
    let (prefix, rest) = id.shard();
    disk.history
        .join("stats")
        .join(prefix)
        .join(format!("{rest}.json"))
}

pub(crate) fn read_head(disk: &Disk, op: Operation) -> Result<Option<CommitId>, StoreError> {
    match fs::read_to_string(head_path(disk)) {
        Ok(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            let id = CommitId::parse(trimmed)
                .map_err(|_| StoreError::internal(op, None, Cause::Corrupt))?;
            Ok(Some(id))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(StoreError::io(op, None, &error)),
    }
}

fn read_commit_obj(
    disk: &Disk,
    id: &CommitId,
    op: Operation,
) -> Result<ParsedCommitObject, StoreError> {
    let bytes = match fs::read(commit_path(disk, id)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(StoreError::NotFound),
        Err(error) => return Err(StoreError::io(op, Some(id.as_str()), &error)),
    };
    parse_canonical_commit_json(&bytes)
        .ok_or_else(|| StoreError::internal(op, Some(id.as_str()), Cause::Corrupt))
}

fn read_tree_raw(disk: &Disk, hash: &TreeHash, op: Operation) -> Result<Vec<u8>, StoreError> {
    fs::read(tree_path(disk, hash)).map_err(|error| StoreError::io(op, Some(hash.as_str()), &error))
}

fn read_tree_obj(disk: &Disk, hash: &TreeHash, op: Operation) -> Result<HistoryTree, StoreError> {
    let bytes = read_tree_raw(disk, hash, op)?;
    parse_canonical_tree_json(&bytes)
        .ok_or_else(|| StoreError::internal(op, Some(hash.as_str()), Cause::Corrupt))
}

fn read_blob_bytes(disk: &Disk, hash: &BlobHash, op: Operation) -> Result<Vec<u8>, StoreError> {
    fs::read(blob_path(disk, hash)).map_err(|error| StoreError::io(op, Some(hash.as_str()), &error))
}

fn read_blob_string(disk: &Disk, hash: &BlobHash, op: Operation) -> Result<String, StoreError> {
    let bytes = read_blob_bytes(disk, hash, op)?;
    String::from_utf8(bytes)
        .map_err(|_| StoreError::internal(op, Some(hash.as_str()), Cause::Corrupt))
}

fn read_stats_optional(
    disk: &Disk,
    id: &CommitId,
    op: Operation,
) -> Result<Option<CommitStats>, StoreError> {
    match fs::read(stats_path(disk, id)) {
        Ok(bytes) => {
            let stats = decode_commit_stats_json(&bytes)
                .ok_or_else(|| StoreError::internal(op, Some(id.as_str()), Cause::Corrupt))?;
            Ok(Some(stats))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(StoreError::io(op, Some(id.as_str()), &error)),
    }
}

/// Reads stats for `id`, recomputing deterministically from immutable objects if
/// missing or from an older `statsVersion` (ADR 0015).
fn load_or_compute_stats(
    disk: &Disk,
    id: &CommitId,
    obj: &ParsedCommitObject,
    op: Operation,
) -> Result<CommitStats, StoreError> {
    if let Some(stats) = read_stats_optional(disk, id, op)?
        && stats.stats_version == STATS_VERSION
    {
        return Ok(stats);
    }
    compute_stats_for_chain(disk, obj.parent_id.as_ref(), &obj.tree_hash, op)
}

fn find_prior_item_counts(
    disk: &Disk,
    start_parent: Option<&CommitId>,
    item_id: &ItemId,
    op: Operation,
) -> Result<Option<ProseCounts>, StoreError> {
    let mut cur = start_parent.cloned();
    while let Some(cid) = cur {
        if let Some(stats) = read_stats_optional(disk, &cid, op)?
            && stats.stats_version == STATS_VERSION
            && let Some(entry) = stats.items.iter().find(|i| &i.item_id == item_id)
        {
            return Ok(Some(ProseCounts {
                words: entry.word_count,
                chars: entry.char_count,
            }));
        }
        let obj = read_commit_obj(disk, &cid, op)?;
        cur = obj.parent_id;
    }
    Ok(None)
}

fn compute_stats_for_chain(
    disk: &Disk,
    parent_id: Option<&CommitId>,
    new_root: &TreeHash,
    op: Operation,
) -> Result<CommitStats, StoreError> {
    let (old_root, prior_total) = match parent_id {
        None => (None, ProseCounts::default()),
        Some(pid) => {
            let parent_obj = read_commit_obj(disk, pid, op)?;
            let parent_stats = load_or_compute_stats(disk, pid, &parent_obj, op)?;
            (
                Some(parent_obj.tree_hash),
                ProseCounts {
                    words: parent_stats.delta.total_words,
                    chars: parent_stats.delta.total_chars,
                },
            )
        }
    };

    compute_commit_stats(
        old_root.as_ref(),
        new_root,
        prior_total,
        |tree_hash| read_tree_obj(disk, tree_hash, op),
        |blob_hash| read_blob_string(disk, blob_hash, op),
        |item_id| find_prior_item_counts(disk, parent_id, item_id, op),
    )
}

fn latest_manual_commit(
    disk: &Disk,
    head: Option<&CommitId>,
    op: Operation,
) -> Result<Option<(CommitId, TreeHash)>, StoreError> {
    let mut cur = head.cloned();
    while let Some(cid) = cur {
        let obj = read_commit_obj(disk, &cid, op)?;
        if obj.kind == CommitKind::Commit {
            return Ok(Some((cid, obj.tree_hash)));
        }
        cur = obj.parent_id;
    }
    Ok(None)
}

fn to_commit_record(id: CommitId, obj: ParsedCommitObject, stats: CommitStats) -> CommitRecord {
    CommitRecord {
        id,
        parent_id: obj.parent_id,
        tree_hash: obj.tree_hash,
        kind: obj.kind,
        message: obj.message,
        created_at: obj.created_at,
        stats: stats.delta,
    }
}

enum UnreadableMode {
    Strict,
    OmitUnreadable,
    CheckOnly,
}

struct ResolvedWorkingTree {
    doc_blobs: BTreeMap<ItemId, BlobHash>,
    /// Newly read bytes for blobs not yet on disk (avoids reading twice).
    loaded_bytes: HashMap<BlobHash, Vec<u8>>,
    any_unreadable: bool,
}

fn resolve_working_blobs(
    state: &mut State,
    op: Operation,
    mode: UnreadableMode,
) -> Result<ResolvedWorkingTree, StoreError> {
    let mut doc_blobs: BTreeMap<ItemId, BlobHash> = BTreeMap::new();
    let mut loaded_bytes: HashMap<BlobHash, Vec<u8>> = HashMap::new();
    let mut unreadable_ids: Vec<ItemId> = Vec::new();
    let mut active_docs: BTreeSet<ItemId> = BTreeSet::new();

    // Collect document (id, relative path) pairs first so we can mutate cache freely.
    let mut docs: Vec<(ItemId, Vec<String>)> = Vec::new();
    collect_doc_paths(state.index.roots(), &mut Vec::new(), &mut docs);

    for (id, rel) in docs {
        active_docs.insert(id.clone());
        let path = state.disk.abs(&rel);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => meta,
            Ok(_) => {
                return Err(StoreError::internal(
                    op,
                    Some(id.as_str()),
                    Cause::Io(io::ErrorKind::NotFound),
                ));
            }
            Err(error) => return Err(StoreError::io(op, Some(id.as_str()), &error)),
        };

        if let Some(cached) = state.hash_cache.lookup(&id, &meta) {
            match cached {
                CachedBlobState::Hash(hash) => {
                    doc_blobs.insert(id, hash.clone());
                }
                CachedBlobState::Unreadable(reason) => {
                    let reason = *reason;
                    if !matches!(mode, UnreadableMode::CheckOnly) {
                        tracing::warn!(%id, %reason, "working document is unreadable during history operation");
                    }
                    unreadable_ids.push(id);
                }
            }
            continue;
        }

        let bytes = match disk::read_stable(&path) {
            Ok(bytes) => bytes,
            Err(ReadFailure::Missing) => {
                return Err(StoreError::internal(
                    op,
                    Some(id.as_str()),
                    Cause::Io(io::ErrorKind::NotFound),
                ));
            }
            Err(ReadFailure::Unstable) => {
                return Err(StoreError::internal(op, Some(id.as_str()), Cause::Unstable));
            }
            Err(ReadFailure::Io(error)) => {
                return Err(StoreError::io(op, Some(id.as_str()), &error));
            }
        };

        let fresh_meta = fs::symlink_metadata(&path).unwrap_or(meta);
        match check_bytes(&bytes) {
            Ok(_) => {
                let hash = blob_hash_of(&bytes);
                state.hash_cache.insert_state(
                    &id,
                    &fresh_meta,
                    CachedBlobState::Hash(hash.clone()),
                );
                if !blob_path(&state.disk, &hash).is_file() {
                    loaded_bytes.entry(hash.clone()).or_insert(bytes);
                }
                doc_blobs.insert(id, hash);
            }
            Err(reason) => {
                state.hash_cache.insert_state(
                    &id,
                    &fresh_meta,
                    CachedBlobState::Unreadable(reason),
                );
                if !matches!(mode, UnreadableMode::CheckOnly) {
                    tracing::warn!(%id, %reason, "working document is unreadable during history operation");
                }
                unreadable_ids.push(id);
            }
        }
    }

    state.hash_cache.retain_ids(&active_docs);

    let any_unreadable = !unreadable_ids.is_empty();
    if any_unreadable && matches!(mode, UnreadableMode::Strict) {
        return Err(StoreError::UnreadableContent {
            item_ids: unreadable_ids,
        });
    }

    Ok(ResolvedWorkingTree {
        doc_blobs,
        loaded_bytes,
        any_unreadable,
    })
}

fn collect_doc_paths(
    nodes: &[Node<String>],
    prefix: &mut Vec<String>,
    out: &mut Vec<(ItemId, Vec<String>)>,
) {
    for node in nodes {
        prefix.push(node.data.clone());
        match node.kind {
            ItemKind::Document => out.push((node.id.clone(), prefix.clone())),
            ItemKind::Folder => collect_doc_paths(&node.children, prefix, out),
        }
        prefix.pop();
    }
}

fn persist_commit(
    state: &mut State,
    op: Operation,
    kind: CommitKind,
    message: Option<CommitMessage>,
    resolved: ResolvedWorkingTree,
    parent: Option<(CommitId, ParsedCommitObject)>,
) -> Result<CommitRecord, StoreError> {
    let (root_tree_hash, tree_objects) = build_tree_objects(&state.index, &resolved.doc_blobs);

    // 1. Persist any missing blobs.
    for (doc_id, hash) in &resolved.doc_blobs {
        let target = blob_path(&state.disk, hash);
        if target.is_file() {
            continue;
        }
        let bytes = if let Some(cached_bytes) = resolved.loaded_bytes.get(hash) {
            cached_bytes.clone()
        } else {
            let rel = state.relative_of(doc_id).ok_or(StoreError::NotFound)?;
            match disk::read_stable(&state.disk.abs(&rel)) {
                Ok(bytes) => bytes,
                Err(ReadFailure::Unstable) => {
                    return Err(StoreError::internal(
                        op,
                        Some(doc_id.as_str()),
                        Cause::Unstable,
                    ));
                }
                Err(ReadFailure::Missing) => {
                    return Err(StoreError::internal(
                        op,
                        Some(doc_id.as_str()),
                        Cause::Io(io::ErrorKind::NotFound),
                    ));
                }
                Err(ReadFailure::Io(error)) => {
                    return Err(StoreError::io(op, Some(doc_id.as_str()), &error));
                }
            }
        };
        disk::write_object_noclobber(&state.disk, &target, &bytes)
            .map_err(|error| StoreError::io(op, Some(hash.as_str()), &error))?;
    }

    // 2. Persist any missing tree objects.
    for obj in &tree_objects {
        let target = tree_path(&state.disk, &obj.hash);
        disk::write_object_noclobber(&state.disk, &target, &obj.canonical_json)
            .map_err(|error| StoreError::io(op, Some(obj.hash.as_str()), &error))?;
    }

    // 3. Build and persist the canonical commit object.
    let parent_created_at = parent.as_ref().map(|(_, p)| p.created_at.as_str());
    let created_at = next_commit_timestamp(parent_created_at);
    let parent_id = parent.as_ref().map(|(id, _)| id.clone());
    let commit_bytes = canonical_commit_json(
        &created_at,
        kind,
        message.as_ref(),
        parent_id.as_ref(),
        &root_tree_hash,
    );
    let commit_id = commit_id_of(&commit_bytes);
    let cpath = commit_path(&state.disk, &commit_id);
    disk::write_object_noclobber(&state.disk, &cpath, &commit_bytes)
        .map_err(|error| StoreError::io(op, Some(commit_id.as_str()), &error))?;

    // 4. Compute and persist sparse derived stats.
    let stats = compute_stats_for_chain(&state.disk, parent_id.as_ref(), &root_tree_hash, op)?;
    let stats_bytes = encode_commit_stats_json(&stats);
    let spath = stats_path(&state.disk, &commit_id);
    disk::write_object_noclobber(&state.disk, &spath, &stats_bytes)
        .map_err(|error| StoreError::io(op, Some(commit_id.as_str()), &error))?;

    // 5. Commit point: atomically update `.writer/history/head`.
    if !state.disk.history.is_dir() {
        fs::create_dir_all(&state.disk.history)
            .map_err(|error| StoreError::io(op, Some(commit_id.as_str()), &error))?;
    }
    state
        .disk
        .step("history.head")
        .and_then(|()| {
            disk::write_atomic(
                &state.disk,
                &head_path(&state.disk),
                format!("{commit_id}\n").as_bytes(),
            )
        })
        .map_err(|error| StoreError::io(op, Some(commit_id.as_str()), &error))?;

    Ok(CommitRecord {
        id: commit_id,
        parent_id,
        tree_hash: root_tree_hash,
        kind,
        message,
        created_at,
        stats: stats.delta,
    })
}

// --- Public operations called by `State` / `FilesystemStore` ---

pub(crate) fn workspace_with_history(
    state: &mut State,
    read_only: bool,
) -> Result<(Vec<WorkspaceItem>, WorkspaceHistoryStatus), StoreError> {
    const OP: Operation = Operation::WorkspaceWithHistory;
    if read_only {
        state.reconcile_in_memory(OP)?;
    } else {
        state.reconcile(OP)?;
    }
    let items = state.index.items();
    let head = read_head(&state.disk, OP)?;
    let manual = latest_manual_commit(&state.disk, head.as_ref(), OP)?;

    let has_uncommitted_changes = match &manual {
        None => !state.index.is_empty(),
        Some((_, manual_tree_hash)) => {
            let resolved = resolve_working_blobs(state, OP, UnreadableMode::CheckOnly)?;
            if resolved.any_unreadable {
                true
            } else {
                let (working_hash, _) = build_tree_objects(&state.index, &resolved.doc_blobs);
                &working_hash != manual_tree_hash
            }
        }
    };

    let status = WorkspaceHistoryStatus {
        head_commit_id: head,
        latest_manual_commit_id: manual.map(|(id, _)| id),
        has_uncommitted_changes,
    };
    Ok((items, status))
}

pub(crate) fn create_commit(
    state: &mut State,
    message: Option<CommitMessage>,
) -> Result<CommitRecord, StoreError> {
    const OP: Operation = Operation::CreateCommit;
    state.ensure_clear_opt(OP, None)?;
    state.reconcile(OP)?;

    let resolved = resolve_working_blobs(state, OP, UnreadableMode::Strict)?;
    let head_id = read_head(&state.disk, OP)?;
    let parent = match head_id {
        Some(id) => {
            let obj = read_commit_obj(&state.disk, &id, OP)?;
            Some((id, obj))
        }
        None => None,
    };

    let (working_tree_hash, _) = build_tree_objects(&state.index, &resolved.doc_blobs);
    match &parent {
        None if state.index.is_empty() => {
            return Err(StoreError::Conflict(Conflict::NothingToCommit));
        }
        Some((_, head_obj))
            if head_obj.kind == CommitKind::Commit && head_obj.tree_hash == working_tree_hash =>
        {
            return Err(StoreError::Conflict(Conflict::NothingToCommit));
        }
        _ => {}
    }

    persist_commit(state, OP, CommitKind::Commit, message, resolved, parent)
}

pub(crate) fn create_snapshot(state: &mut State) -> Result<Option<CommitRecord>, StoreError> {
    const OP: Operation = Operation::CreateSnapshot;
    state.ensure_clear_opt(OP, None)?;
    state.reconcile(OP)?;

    let resolved = resolve_working_blobs(state, OP, UnreadableMode::Strict)?;
    let head_id = read_head(&state.disk, OP)?;
    let parent = match head_id {
        Some(id) => {
            let obj = read_commit_obj(&state.disk, &id, OP)?;
            Some((id, obj))
        }
        None => None,
    };

    let (working_tree_hash, _) = build_tree_objects(&state.index, &resolved.doc_blobs);
    match &parent {
        None if state.index.is_empty() => return Ok(None),
        Some((_, head_obj)) if head_obj.tree_hash == working_tree_hash => return Ok(None),
        _ => {}
    }

    let record = persist_commit(state, OP, CommitKind::Snapshot, None, resolved, parent)?;
    Ok(Some(record))
}

fn create_pre_restore_safety_snapshot(
    state: &mut State,
    op: Operation,
) -> Result<Option<CommitId>, StoreError> {
    let resolved = resolve_working_blobs(state, op, UnreadableMode::OmitUnreadable)?;
    let head_id = read_head(&state.disk, op)?;
    let parent = match head_id {
        Some(id) => {
            let obj = read_commit_obj(&state.disk, &id, op)?;
            Some((id, obj))
        }
        None => None,
    };

    let (working_tree_hash, _) = build_tree_objects(&state.index, &resolved.doc_blobs);
    let empty_tree_hash = tree_hash_of(&canonical_tree_json(&HistoryTree::default()));
    match &parent {
        None if working_tree_hash == empty_tree_hash => return Ok(None),
        Some((_, head_obj)) if head_obj.tree_hash == working_tree_hash => return Ok(None),
        _ => {}
    }

    let record = persist_commit(state, op, CommitKind::Snapshot, None, resolved, parent)?;
    Ok(Some(record.id))
}

pub(crate) fn list_commits(
    disk: &Disk,
    query: CommitListQuery,
) -> Result<Page<CommitRecord>, StoreError> {
    const OP: Operation = Operation::ListCommits;
    let limit = resolve_page_limit(query.limit)?;
    let start_id = match query.cursor.as_deref() {
        Some(raw) => {
            let decoded = CommitCursor::decode(raw, query.kind, query.item_id.as_ref())?;
            // Verify cursor references a real commit.
            let _ = read_commit_obj(disk, &decoded.commit_id, OP)
                .map_err(|_| StoreError::InvalidCursor(CursorError::InvalidCursor))?;
            Some(decoded.commit_id)
        }
        None => read_head(disk, OP)?,
    };

    let mut items = Vec::with_capacity(limit);
    let mut next_cursor = None;
    let mut cur = start_id;

    while let Some(cid) = cur {
        let obj = read_commit_obj(disk, &cid, OP)?;
        let parent_next = obj.parent_id.clone();

        let kind_matches = query.kind.is_none_or(|k| obj.kind == k);
        if kind_matches {
            let stats = load_or_compute_stats(disk, &cid, &obj, OP)?;
            let item_matches = query
                .item_id
                .as_ref()
                .is_none_or(|target| stats.items.iter().any(|entry| &entry.item_id == target));
            if item_matches {
                if items.len() == limit {
                    next_cursor = Some(
                        CommitCursor {
                            commit_id: cid,
                            kind: query.kind,
                            item_id: query.item_id.clone(),
                        }
                        .encode(),
                    );
                    break;
                }
                items.push(to_commit_record(cid, obj, stats));
            }
        }
        cur = parent_next;
    }

    Ok(Page { items, next_cursor })
}

pub(crate) fn get_commit(disk: &Disk, id: &CommitId) -> Result<CommitRecord, StoreError> {
    const OP: Operation = Operation::GetCommit;
    let obj = read_commit_obj(disk, id, OP)?;
    let stats = load_or_compute_stats(disk, id, &obj, OP)?;
    Ok(to_commit_record(id.clone(), obj, stats))
}

pub(crate) fn get_commit_tree(
    disk: &Disk,
    id: &CommitId,
) -> Result<Vec<WorkspaceItem>, StoreError> {
    const OP: Operation = Operation::GetCommitTree;
    let obj = read_commit_obj(disk, id, OP)?;
    let flat = flatten_commit_tree(&obj.tree_hash, |hash| read_tree_obj(disk, hash, OP))?;
    Ok(flat
        .into_iter()
        .map(FlattenedCommitItem::into_workspace_item)
        .collect())
}

pub(crate) fn get_commit_document(
    disk: &Disk,
    commit_id: &CommitId,
    doc_id: &ItemId,
) -> Result<CommitDocument, StoreError> {
    const OP: Operation = Operation::GetCommitDocument;
    let obj = read_commit_obj(disk, commit_id, OP)?;
    let flat = flatten_commit_tree(&obj.tree_hash, |hash| read_tree_obj(disk, hash, OP))?;
    let item = flat
        .into_iter()
        .find(|i| &i.id == doc_id && i.kind == ItemKind::Document)
        .ok_or(StoreError::NotFound)?;
    let blob_hash = item
        .blob
        .ok_or_else(|| StoreError::internal(OP, Some(doc_id.as_str()), Cause::Corrupt))?;
    let raw = read_blob_string(disk, &blob_hash, OP)?;
    let markdown = Markdown::parse(raw)
        .map_err(|_| StoreError::internal(OP, Some(doc_id.as_str()), Cause::Corrupt))?;
    Ok(CommitDocument {
        id: item.id,
        commit_id: commit_id.clone(),
        title: item.title,
        language: item.language.unwrap_or_default(),
        markdown,
    })
}

pub(crate) fn get_commit_stats(disk: &Disk, id: &CommitId) -> Result<CommitStats, StoreError> {
    const OP: Operation = Operation::GetCommitStats;
    let obj = read_commit_obj(disk, id, OP)?;
    load_or_compute_stats(disk, id, &obj, OP)
}

/// Outcome of reading progress under the shared lock: either the completed
/// report, or a signal that at least one required stats file is missing or
/// outdated and must be recomputed under the exclusive lock.
pub(crate) enum ProgressLookup {
    Ready(ProgressReport),
    NeedsRecompute,
}

fn load_progress_stats(
    disk: &Disk,
    cid: &CommitId,
    obj: &ParsedCommitObject,
    require_fresh_stats: bool,
    op: Operation,
) -> Result<Option<CommitStats>, StoreError> {
    if require_fresh_stats {
        match read_stats_optional(disk, cid, op)? {
            Some(stats) if stats.stats_version == STATS_VERSION => Ok(Some(stats)),
            _ => Ok(None),
        }
    } else {
        Ok(Some(load_or_compute_stats(disk, cid, obj, op)?))
    }
}

/// Recomputes and atomically persists any missing or outdated commit stats
/// files in topological (root-to-HEAD) order (ADR 0015).
pub(crate) fn recompute_missing_stats(disk: &Disk, op: Operation) -> Result<(), StoreError> {
    let Some(head) = read_head(disk, op)? else {
        return Ok(());
    };
    let mut chain: Vec<(CommitId, ParsedCommitObject)> = Vec::new();
    let mut cur = Some(head);
    while let Some(cid) = cur {
        let obj = read_commit_obj(disk, &cid, op)?;
        let parent = obj.parent_id.clone();
        chain.push((cid, obj));
        cur = parent;
    }
    chain.reverse();

    let mut latest_counts: BTreeMap<ItemId, ProseCounts> = BTreeMap::new();
    let mut prior_total = ProseCounts::default();
    let mut prior_tree: Option<TreeHash> = None;
    let mut recomputing = false;

    for (cid, obj) in &chain {
        let existing = read_stats_optional(disk, cid, op)?;
        if !recomputing
            && let Some(stats) = existing
            && stats.stats_version == STATS_VERSION
        {
            for item in &stats.items {
                latest_counts.insert(
                    item.item_id.clone(),
                    ProseCounts {
                        words: item.word_count,
                        chars: item.char_count,
                    },
                );
            }
            prior_total = ProseCounts {
                words: stats.delta.total_words,
                chars: stats.delta.total_chars,
            };
            prior_tree = Some(obj.tree_hash.clone());
            continue;
        }
        recomputing = true;

        let stats = compute_commit_stats(
            prior_tree.as_ref(),
            &obj.tree_hash,
            prior_total,
            |tree_hash| read_tree_obj(disk, tree_hash, op),
            |blob_hash| read_blob_string(disk, blob_hash, op),
            |item_id| Ok(latest_counts.get(item_id).copied()),
        )?;

        let spath = stats_path(disk, cid);
        if let Some(parent_dir) = spath.parent()
            && !parent_dir.is_dir()
        {
            fs::create_dir_all(parent_dir)
                .map_err(|e| StoreError::io(op, Some(cid.as_str()), &e))?;
        }
        let stats_bytes = encode_commit_stats_json(&stats);
        disk::write_atomic(disk, &spath, &stats_bytes)
            .map_err(|e| StoreError::io(op, Some(cid.as_str()), &e))?;

        for item in &stats.items {
            latest_counts.insert(
                item.item_id.clone(),
                ProseCounts {
                    words: item.word_count,
                    chars: item.char_count,
                },
            );
        }
        prior_total = ProseCounts {
            words: stats.delta.total_words,
            chars: stats.delta.total_chars,
        };
        prior_tree = Some(obj.tree_hash.clone());
    }
    Ok(())
}

/// Computes writing progress over stored sparse per-commit stats (ADR 0015).
/// When `require_fresh_stats` is `true`, returns [`ProgressLookup::NeedsRecompute`]
/// on the first required stats file that is missing or outdated so the caller
/// can recompute once under the exclusive lock without scanning history twice.
pub(crate) fn get_progress(
    state: &State,
    query: ProgressQuery,
    require_fresh_stats: bool,
) -> Result<ProgressLookup, StoreError> {
    const OP: Operation = Operation::GetProgress;
    let working_items = state.index.items();
    let working_map: BTreeMap<ItemId, &WorkspaceItem> = working_items
        .iter()
        .map(|item| (item.id.clone(), item))
        .collect();

    // Load commit chain chronologically (oldest to newest) once.
    let mut chain: Vec<(CommitId, ParsedCommitObject, u64)> = Vec::new();
    let mut cur = read_head(&state.disk, OP)?;
    while let Some(cid) = cur {
        let obj = read_commit_obj(&state.disk, &cid, OP)?;
        let ts_ms = parse_utc_rfc3339_millis(&obj.created_at)
            .ok_or_else(|| StoreError::internal(OP, Some(cid.as_str()), Cause::Corrupt))?;
        let parent = obj.parent_id.clone();
        chain.push((cid, obj, ts_ms));
        cur = parent;
    }
    chain.reverse();

    let mut before_indices: Vec<usize> = Vec::new();
    let mut in_range_indices: Vec<usize> = Vec::new();
    let mut after_indices: Vec<usize> = Vec::new();
    for (idx, (_, _, ts_ms)) in chain.iter().enumerate() {
        if *ts_ms < query.from_ms {
            before_indices.push(idx);
        } else if *ts_ms <= query.to_ms {
            in_range_indices.push(idx);
        } else {
            after_indices.push(idx);
        }
    }

    // Cache loaded tree objects across commits in this query.
    let mut tree_cache: BTreeMap<TreeHash, HistoryTree> = BTreeMap::new();
    let mut load_tree_cached = |hash: &TreeHash| -> Result<HistoryTree, StoreError> {
        if let Some(tree) = tree_cache.get(hash) {
            return Ok(tree.clone());
        }
        let tree = read_tree_obj(&state.disk, hash, OP)?;
        tree_cache.insert(hash.clone(), tree.clone());
        Ok(tree)
    };

    let mut baseline = ProseCounts::default();
    let mut commits_in_range: Vec<ProgressCommitInput> = Vec::new();
    let mut last_commit_for_item: BTreeMap<ItemId, (TreeHash, Option<TreeHash>)> = BTreeMap::new();

    if let Some(ref target_id) = query.item_id {
        let mut item_seen_in_history = false;

        // Baseline: walk backwards from just before `from_ms` and stop at the
        // first sparse stats entry for `target_id`.
        for &idx in before_indices.iter().rev() {
            let (ref cid, ref obj, _) = chain[idx];
            let Some(stats) = load_progress_stats(&state.disk, cid, obj, require_fresh_stats, OP)?
            else {
                return Ok(ProgressLookup::NeedsRecompute);
            };
            if let Some(target_entry) = stats.items.iter().find(|e| &e.item_id == target_id) {
                item_seen_in_history = true;
                baseline = ProseCounts {
                    words: target_entry.word_count,
                    chars: target_entry.char_count,
                };
                break;
            }
        }

        for &idx in &in_range_indices {
            let (ref cid, ref obj, ts_ms) = chain[idx];
            let parent_tree_hash = if idx > 0 {
                Some(chain[idx - 1].1.tree_hash.clone())
            } else {
                None
            };
            let Some(stats) = load_progress_stats(&state.disk, cid, obj, require_fresh_stats, OP)?
            else {
                return Ok(ProgressLookup::NeedsRecompute);
            };
            if let Some(target_entry) = stats.items.iter().find(|e| &e.item_id == target_id) {
                item_seen_in_history = true;
                if query.group_by == ProgressGroupBy::Commit
                    && commits_in_range.len() >= MAX_PROGRESS_COMMITS
                {
                    return Err(StoreError::InvalidProgressQuery(
                        ProgressQueryError::RangeTooLarge,
                    ));
                }
                let scoped_items = match target_entry.kind {
                    ItemKind::Document => vec![target_entry.clone()],
                    ItemKind::Folder => {
                        let (all_c, desc_c) = collect_tree_membership(
                            &obj.tree_hash,
                            target_id,
                            &mut load_tree_cached,
                        )?;
                        let desc_p = match parent_tree_hash.as_ref() {
                            Some(ph) => {
                                collect_tree_membership(ph, target_id, &mut load_tree_cached)?.1
                            }
                            None => BTreeSet::new(),
                        };
                        stats
                            .items
                            .iter()
                            .filter(|entry| {
                                &entry.item_id != target_id
                                    && (desc_c.contains(&entry.item_id)
                                        || (!all_c.contains(&entry.item_id)
                                            && desc_p.contains(&entry.item_id)))
                            })
                            .cloned()
                            .collect()
                    }
                };
                for entry in &scoped_items {
                    last_commit_for_item.insert(
                        entry.item_id.clone(),
                        (obj.tree_hash.clone(), parent_tree_hash.clone()),
                    );
                }
                commits_in_range.push(ProgressCommitInput {
                    commit_id: cid.clone(),
                    kind: obj.kind,
                    message: obj.message.clone(),
                    created_at: obj.created_at.clone(),
                    created_at_ms: ts_ms,
                    delta: CommitDelta {
                        words_added: target_entry.words_added,
                        words_removed: target_entry.words_removed,
                        chars_added: target_entry.chars_added,
                        chars_removed: target_entry.chars_removed,
                        total_words: target_entry.word_count,
                        total_chars: target_entry.char_count,
                    },
                    scoped_items,
                });
            }
        }

        if !working_map.contains_key(target_id) && !item_seen_in_history {
            for &idx in &after_indices {
                let (ref cid, ref obj, _) = chain[idx];
                let Some(stats) =
                    load_progress_stats(&state.disk, cid, obj, require_fresh_stats, OP)?
                else {
                    return Ok(ProgressLookup::NeedsRecompute);
                };
                if stats.items.iter().any(|entry| &entry.item_id == target_id) {
                    item_seen_in_history = true;
                    break;
                }
            }
            if !item_seen_in_history {
                return Err(StoreError::NotFound);
            }
        }
    } else {
        // Workspace scope: only the single commit immediately before `from_ms`
        // is needed for the baseline cumulative total.
        if let Some(&idx) = before_indices.last() {
            let (ref cid, ref obj, _) = chain[idx];
            let Some(stats) = load_progress_stats(&state.disk, cid, obj, require_fresh_stats, OP)?
            else {
                return Ok(ProgressLookup::NeedsRecompute);
            };
            baseline = ProseCounts {
                words: stats.delta.total_words,
                chars: stats.delta.total_chars,
            };
        }

        for &idx in &in_range_indices {
            let (ref cid, ref obj, ts_ms) = chain[idx];
            let parent_tree_hash = if idx > 0 {
                Some(chain[idx - 1].1.tree_hash.clone())
            } else {
                None
            };
            let Some(stats) = load_progress_stats(&state.disk, cid, obj, require_fresh_stats, OP)?
            else {
                return Ok(ProgressLookup::NeedsRecompute);
            };
            if query.group_by == ProgressGroupBy::Commit
                && commits_in_range.len() >= MAX_PROGRESS_COMMITS
            {
                return Err(StoreError::InvalidProgressQuery(
                    ProgressQueryError::RangeTooLarge,
                ));
            }
            for entry in &stats.items {
                last_commit_for_item.insert(
                    entry.item_id.clone(),
                    (obj.tree_hash.clone(), parent_tree_hash.clone()),
                );
            }
            commits_in_range.push(ProgressCommitInput {
                commit_id: cid.clone(),
                kind: obj.kind,
                message: obj.message.clone(),
                created_at: obj.created_at.clone(),
                created_at_ms: ts_ms,
                delta: stats.delta,
                scoped_items: stats.items,
            });
        }
    }

    let mut item_meta: BTreeMap<ItemId, ProgressItemMeta> = BTreeMap::new();
    for (item_id, (tree_hash, parent_tree_hash)) in last_commit_for_item {
        if let Some(working) = working_map.get(&item_id) {
            item_meta.insert(
                item_id,
                ProgressItemMeta {
                    title: working.title.clone(),
                    parent_id: working.parent_id.clone(),
                    deleted: false,
                },
            );
        } else {
            let mut found = find_item_title_in_tree(&tree_hash, &item_id, &mut load_tree_cached)?;
            if found.is_none()
                && let Some(ref ph) = parent_tree_hash
            {
                found = find_item_title_in_tree(ph, &item_id, &mut load_tree_cached)?;
            }
            if let Some(title) = found {
                item_meta.insert(
                    item_id,
                    ProgressItemMeta {
                        title,
                        parent_id: None,
                        deleted: true,
                    },
                );
            }
        }
    }

    build_progress_report(&query, baseline, commits_in_range, &item_meta)
        .map(ProgressLookup::Ready)
        .map_err(StoreError::from)
}

// --- Restore and Two-Phase Roll-Forward Recovery (ADR 0015) ---

fn check_removed_folders_clean(
    disk: &Disk,
    index: &Index,
    target_folder_ids: &BTreeSet<ItemId>,
    op: Operation,
) -> Result<(), StoreError> {
    fn check_node(
        disk: &Disk,
        node: &Node<String>,
        path: &mut Vec<String>,
        target_folder_ids: &BTreeSet<ItemId>,
        op: Operation,
    ) -> Result<(), StoreError> {
        if node.kind != ItemKind::Folder {
            return Ok(());
        }
        path.push(node.data.clone());
        if !target_folder_ids.contains(&node.id) {
            let dir = disk.abs(path);
            let tracked: HashMap<&str, ItemKind> = node
                .children
                .iter()
                .map(|child| (child.data.as_str(), child.kind))
                .collect();
            for entry in fs::read_dir(&dir).map_err(|e| StoreError::io(op, None, &e))? {
                let entry = entry.map_err(|e| StoreError::io(op, None, &e))?;
                let Ok(name) = entry.file_name().into_string() else {
                    return Err(StoreError::Conflict(
                        Conflict::UntrackedEntriesInRemovedFolder,
                    ));
                };
                if name.starts_with('.') {
                    return Err(StoreError::Conflict(
                        Conflict::UntrackedEntriesInRemovedFolder,
                    ));
                }
                let file_type = entry
                    .file_type()
                    .map_err(|e| StoreError::io(op, None, &e))?;
                if file_type.is_symlink() {
                    return Err(StoreError::Conflict(
                        Conflict::UntrackedEntriesInRemovedFolder,
                    ));
                }
                let expected = tracked.get(name.as_str()).copied();
                let matches = match expected {
                    Some(ItemKind::Folder) => file_type.is_dir(),
                    Some(ItemKind::Document) => file_type.is_file(),
                    None => false,
                };
                if !matches {
                    return Err(StoreError::Conflict(
                        Conflict::UntrackedEntriesInRemovedFolder,
                    ));
                }
            }
        }
        for child in &node.children {
            check_node(disk, child, path, target_folder_ids, op)?;
        }
        path.pop();
        Ok(())
    }

    let mut path = Vec::new();
    for root in index.roots() {
        check_node(disk, root, &mut path, target_folder_ids, op)?;
    }
    Ok(())
}

fn untracked_collision_keys(
    dir: &Path,
    tracked_children: &[Node<String>],
) -> io::Result<HashSet<String>> {
    let tracked: HashSet<&str> = tracked_children
        .iter()
        .map(|child| child.data.as_str())
        .collect();
    let mut keys = HashSet::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !tracked.contains(name_str.as_ref()) {
            keys.insert(names::collision_key(&name_str));
        }
    }
    Ok(keys)
}

fn choose_planned_name(taken: &mut HashSet<String>, title: &str, kind: ItemKind) -> String {
    let stem = names::stem(title, kind);
    let mut n = 1;
    loop {
        let name = names::file_name(&stem, kind, n);
        n += 1;
        let key = names::collision_key(&name);
        if taken.insert(key) {
            return name;
        }
    }
}

fn subtree_height(nodes: &[Node<String>]) -> usize {
    nodes
        .iter()
        .map(|n| 1 + subtree_height(&n.children))
        .max()
        .unwrap_or(0)
}

fn build_recovery_subtree(
    root_item: &FlattenedCommitItem,
    by_parent: &BTreeMap<Option<ItemId>, Vec<&FlattenedCommitItem>>,
    existing_index: &Index,
) -> Node<String> {
    let mut node = Node::new(
        root_item.id.clone(),
        root_item.kind,
        root_item.title.clone(),
        String::new(),
    );
    if let Some(lang) = root_item.language {
        node = node.with_language(lang);
    }
    if root_item.kind == ItemKind::Folder
        && let Some(children) = by_parent.get(&Some(root_item.id.clone()))
    {
        for child in children {
            if existing_index.find(&child.id, ItemKind::Folder).is_ok()
                || existing_index.find(&child.id, ItemKind::Document).is_ok()
            {
                // Already exists elsewhere in working tree: do not duplicate (ADR 0015).
                continue;
            }
            node.children
                .push(build_recovery_subtree(child, by_parent, existing_index));
        }
    }
    node
}

fn assign_names_for_new_subtree(node: &mut Node<String>, parent_taken: &mut HashSet<String>) {
    node.data = choose_planned_name(parent_taken, node.title.as_str(), node.kind);
    if node.kind == ItemKind::Folder {
        let mut child_taken = HashSet::new();
        for child in &mut node.children {
            assign_names_for_new_subtree(child, &mut child_taken);
        }
    }
}

pub(crate) fn restore_commit(
    state: &mut State,
    commit_id: &CommitId,
    item_id: Option<&ItemId>,
) -> Result<RestoreOutcome, StoreError> {
    const OP: Operation = Operation::RestoreCommit;
    state.ensure_clear_opt(OP, item_id)?;
    state.reconcile(OP)?;

    let commit_obj = read_commit_obj(&state.disk, commit_id, OP)?;
    let target_flat = flatten_commit_tree(&commit_obj.tree_hash, |hash| {
        read_tree_obj(&state.disk, hash, OP)
    })?;

    if let Some(target_item_id) = item_id {
        let target_item = target_flat
            .iter()
            .find(|i| &i.id == target_item_id)
            .ok_or(StoreError::NotFound)?
            .clone();

        let existing_doc = state.index.find(target_item_id, ItemKind::Document).is_ok();
        let existing_folder = state.index.find(target_item_id, ItemKind::Folder).is_ok();

        // Pre-flight checks before any write or safety snapshot.
        match (target_item.kind, existing_doc, existing_folder) {
            (ItemKind::Document, true, false) => {
                // Existing document restore: always allowed (even if current file is unreadable).
                let safety_snapshot_id = create_pre_restore_safety_snapshot(state, OP)?;
                let blob_hash = target_item.blob.ok_or_else(|| {
                    StoreError::internal(OP, Some(target_item_id.as_str()), Cause::Corrupt)
                })?;
                let bytes = read_blob_bytes(&state.disk, &blob_hash, OP)?;
                let rel = state
                    .relative_of(target_item_id)
                    .ok_or(StoreError::NotFound)?;
                let path = state.disk.abs(&rel);
                disk::write_atomic(&state.disk, &path, &bytes)
                    .map_err(|e| StoreError::io(OP, Some(target_item_id.as_str()), &e))?;
                state
                    .hash_cache
                    .record_hash_for_path(target_item_id, &path, blob_hash);

                let target_lang = target_item.language.unwrap_or_default();
                let needs_lang_update = state
                    .index
                    .find(target_item_id, ItemKind::Document)
                    .is_ok_and(|node| node.language != Some(target_lang));
                if needs_lang_update {
                    let before = state.index.clone();
                    if let Some(node) = state.index.get_mut(target_item_id) {
                        node.language = Some(target_lang);
                    }
                    if let Err(error) = index::save(&state.disk, &state.index, None) {
                        state.index = before;
                        return Err(StoreError::io(OP, Some(target_item_id.as_str()), &error));
                    }
                }
                return Ok(RestoreOutcome {
                    restored_commit_id: commit_id.clone(),
                    safety_snapshot_id,
                    restored_item_id: Some(target_item_id.clone()),
                });
            }
            (ItemKind::Folder, _, true)
            | (ItemKind::Document, _, true)
            | (ItemKind::Folder, true, false) => {
                return Err(StoreError::Conflict(Conflict::RestoreTargetConflict));
            }
            (ItemKind::Document, false, false) => {
                // Single deleted document recovery.
                let dest_parent = target_item
                    .parent_id
                    .as_ref()
                    .filter(|pid| state.index.find(pid, ItemKind::Folder).is_ok())
                    .cloned();
                let parent_depth = dest_parent
                    .as_ref()
                    .and_then(|pid| state.index.lineage(pid).map(|l| l.len()))
                    .unwrap_or(0);
                if state.index.len() + 1 > MAX_ITEMS {
                    return Err(StoreError::Invalid(Violation::ItemLimit));
                }
                if parent_depth + 1 > MAX_DEPTH {
                    return Err(StoreError::Invalid(Violation::DepthLimit));
                }

                let blob_hash = target_item.blob.ok_or_else(|| {
                    StoreError::internal(OP, Some(target_item_id.as_str()), Cause::Corrupt)
                })?;
                let bytes = read_blob_bytes(&state.disk, &blob_hash, OP)?;
                let markdown = decode(bytes).map_err(|_| {
                    StoreError::internal(OP, Some(target_item_id.as_str()), Cause::Corrupt)
                })?;

                let safety_snapshot_id = create_pre_restore_safety_snapshot(state, OP)?;
                let new_item = NewItem::document(
                    target_item.id.clone(),
                    target_item.title.clone(),
                    Placement {
                        parent_id: dest_parent,
                        before_id: None,
                    },
                    markdown,
                    target_item.language.unwrap_or_default(),
                );
                let _ = state.create(&new_item)?;
                return Ok(RestoreOutcome {
                    restored_commit_id: commit_id.clone(),
                    safety_snapshot_id,
                    restored_item_id: Some(target_item_id.clone()),
                });
            }
            (ItemKind::Folder, false, false) => {
                // Deleted folder recovery (multi-item two-phase restore starting at `apply`).
                let mut by_parent: BTreeMap<Option<ItemId>, Vec<&FlattenedCommitItem>> =
                    BTreeMap::new();
                for item in &target_flat {
                    by_parent
                        .entry(item.parent_id.clone())
                        .or_default()
                        .push(item);
                }
                let mut subtree = build_recovery_subtree(&target_item, &by_parent, &state.index);
                let recovery_count = subtree.count();
                let recovery_height = 1 + subtree_height(&subtree.children);

                let dest_parent = target_item
                    .parent_id
                    .as_ref()
                    .filter(|pid| state.index.find(pid, ItemKind::Folder).is_ok())
                    .cloned();
                let parent_depth = dest_parent
                    .as_ref()
                    .and_then(|pid| state.index.lineage(pid).map(|l| l.len()))
                    .unwrap_or(0);
                if state.index.len() + recovery_count > MAX_ITEMS {
                    return Err(StoreError::Invalid(Violation::ItemLimit));
                }
                if parent_depth + recovery_height > MAX_DEPTH {
                    return Err(StoreError::Invalid(Violation::DepthLimit));
                }

                let safety_snapshot_id = create_pre_restore_safety_snapshot(state, OP)?;

                // Plan final disk names against existing siblings + untracked entries in dest_parent.
                let dest_dir = match &dest_parent {
                    None => state.disk.root.clone(),
                    Some(pid) => {
                        let rel = state.relative_of(pid).ok_or(StoreError::NotFound)?;
                        state.disk.abs(&rel)
                    }
                };
                let mut parent_taken = HashSet::new();
                for entry in fs::read_dir(&dest_dir).map_err(|e| StoreError::io(OP, None, &e))? {
                    let entry = entry.map_err(|e| StoreError::io(OP, None, &e))?;
                    parent_taken.insert(names::collision_key(&entry.file_name().to_string_lossy()));
                }
                assign_names_for_new_subtree(&mut subtree, &mut parent_taken);

                let mut planned_index = state.index.clone();
                let dest_len = planned_index
                    .children(dest_parent.as_ref())
                    .ok_or(StoreError::NotFound)?
                    .len();
                let position = Position {
                    parent_id: dest_parent,
                    index: dest_len,
                };
                if planned_index.insert(&position, subtree).is_err() {
                    return Err(StoreError::Conflict(Conflict::MissingParent));
                }

                let pending = PendingRestore {
                    phase: RestorePhase::Apply,
                    commit_id: commit_id.as_str().to_owned(),
                    item_id: Some(target_item_id.as_str().to_owned()),
                    stage_id: new_id().to_string(),
                    vacate: Vec::new(),
                    retained_folders: Vec::new(),
                    remove_folders: Vec::new(),
                    target_items: index::entries_from_index(&planned_index),
                };
                execute_pending_restore(state, pending, OP)?;
                return Ok(RestoreOutcome {
                    restored_commit_id: commit_id.clone(),
                    safety_snapshot_id,
                    restored_item_id: Some(target_item_id.clone()),
                });
            }
        }
    }

    // Whole-workspace restore (`item_id` omitted).
    let target_folder_ids: BTreeSet<ItemId> = target_flat
        .iter()
        .filter(|i| i.kind == ItemKind::Folder)
        .map(|i| i.id.clone())
        .collect();

    // Step 1: Pre-flight check for untracked/unlisted entries in any folder that would be removed.
    check_removed_folders_clean(&state.disk, &state.index, &target_folder_ids, OP)?;

    // Step 2: Pre-restore safety snapshot (omitting unreadable working files).
    let safety_snapshot_id = create_pre_restore_safety_snapshot(state, OP)?;

    // Step 3: Plan the complete target index deterministically before mutating disk.
    let mut untracked_by_folder: HashMap<Option<ItemId>, HashSet<String>> = HashMap::new();
    untracked_by_folder.insert(
        None,
        untracked_collision_keys(&state.disk.root, state.index.roots())
            .map_err(|e| StoreError::io(OP, None, &e))?,
    );
    collect_retained_untracked_keys(
        &state.disk,
        state.index.roots(),
        &mut Vec::new(),
        &target_folder_ids,
        &mut untracked_by_folder,
    )
    .map_err(|e| StoreError::io(OP, None, &e))?;

    let mut target_by_parent: BTreeMap<Option<ItemId>, Vec<&FlattenedCommitItem>> = BTreeMap::new();
    let mut target_blobs: HashMap<ItemId, BlobHash> = HashMap::new();
    for item in &target_flat {
        target_by_parent
            .entry(item.parent_id.clone())
            .or_default()
            .push(item);
        if let Some(blob) = &item.blob {
            target_blobs.insert(item.id.clone(), blob.clone());
        }
    }

    let planned_roots = plan_whole_tree(None, &target_by_parent, &untracked_by_folder);
    let planned_index = Tree::from_roots(planned_roots);

    // Collect pre-restore paths & identities for vacate, retained_folders, and remove_folders.
    let mut old_docs: Vec<(ItemId, Vec<String>)> = Vec::new();
    collect_doc_paths(state.index.roots(), &mut Vec::new(), &mut old_docs);

    let mut vacate: Vec<VacateEntry> = Vec::new();
    for (doc_id, old_path) in old_docs {
        let abs = state.disk.abs(&old_path);
        let Ok(meta) = fs::symlink_metadata(&abs) else {
            continue;
        };
        let file_id = identity(&meta);
        let keep_in_place = planned_index
            .lineage(&doc_id)
            .map(|l| l.into_iter().map(|n| n.data.clone()).collect::<Vec<_>>())
            .is_some_and(|new_path| {
                if new_path != old_path {
                    return false;
                }
                let Some(expected_blob) = target_blobs.get(&doc_id) else {
                    return false;
                };
                match disk::read_stable(&abs) {
                    Ok(bytes) => blob_hash_of(&bytes) == *expected_blob,
                    Err(_) => false,
                }
            });
        if !keep_in_place {
            vacate.push(VacateEntry {
                path: old_path,
                identity: file_id,
            });
        }
    }

    // Collect all pre-restore folders in deepest-first order (post-order).
    let mut old_folders: Vec<(ItemId, Vec<String>)> = Vec::new();
    collect_folder_paths_post_order(state.index.roots(), &mut Vec::new(), &mut old_folders);

    let mut retained_folders: Vec<RetainedFolder> = Vec::new();
    let mut remove_folders: Vec<VacateEntry> = Vec::new();
    for (fid, old_path) in old_folders {
        let abs = state.disk.abs(&old_path);
        let Ok(meta) = fs::symlink_metadata(&abs) else {
            continue;
        };
        let file_id = identity(&meta);
        if target_folder_ids.contains(&fid) {
            let new_path: Vec<String> = planned_index
                .lineage(&fid)
                .map(|l| l.into_iter().map(|n| n.data.clone()).collect())
                .unwrap_or_default();
            if new_path != old_path {
                retained_folders.push(RetainedFolder {
                    item_id: fid.as_str().to_owned(),
                    path: old_path,
                    identity: file_id,
                });
            }
        } else {
            remove_folders.push(VacateEntry {
                path: old_path,
                identity: file_id,
            });
        }
    }

    let pending = PendingRestore {
        phase: RestorePhase::Vacate,
        commit_id: commit_id.as_str().to_owned(),
        item_id: None,
        stage_id: new_id().to_string(),
        vacate,
        retained_folders,
        remove_folders,
        target_items: index::entries_from_index(&planned_index),
    };
    execute_pending_restore(state, pending, OP)?;

    Ok(RestoreOutcome {
        restored_commit_id: commit_id.clone(),
        safety_snapshot_id,
        restored_item_id: None,
    })
}

fn collect_retained_untracked_keys(
    disk: &Disk,
    nodes: &[Node<String>],
    prefix: &mut Vec<String>,
    target_folder_ids: &BTreeSet<ItemId>,
    out: &mut HashMap<Option<ItemId>, HashSet<String>>,
) -> io::Result<()> {
    for node in nodes {
        if node.kind == ItemKind::Folder {
            prefix.push(node.data.clone());
            if target_folder_ids.contains(&node.id) {
                let dir = disk.abs(prefix);
                out.insert(
                    Some(node.id.clone()),
                    untracked_collision_keys(&dir, &node.children)?,
                );
            }
            collect_retained_untracked_keys(disk, &node.children, prefix, target_folder_ids, out)?;
            prefix.pop();
        }
    }
    Ok(())
}

fn collect_folder_paths_post_order(
    nodes: &[Node<String>],
    prefix: &mut Vec<String>,
    out: &mut Vec<(ItemId, Vec<String>)>,
) {
    for node in nodes {
        if node.kind == ItemKind::Folder {
            prefix.push(node.data.clone());
            collect_folder_paths_post_order(&node.children, prefix, out);
            out.push((node.id.clone(), prefix.clone()));
            prefix.pop();
        }
    }
}

fn plan_whole_tree(
    parent_id: Option<&ItemId>,
    by_parent: &BTreeMap<Option<ItemId>, Vec<&FlattenedCommitItem>>,
    untracked_by_folder: &HashMap<Option<ItemId>, HashSet<String>>,
) -> Vec<Node<String>> {
    let Some(children) = by_parent.get(&parent_id.cloned()) else {
        return Vec::new();
    };
    let mut taken = untracked_by_folder
        .get(&parent_id.cloned())
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::with_capacity(children.len());
    for item in children {
        let name = choose_planned_name(&mut taken, item.title.as_str(), item.kind);
        let mut node = Node::new(item.id.clone(), item.kind, item.title.clone(), name);
        if let Some(lang) = item.language {
            node = node.with_language(lang);
        }
        if item.kind == ItemKind::Folder {
            node.children = plan_whole_tree(Some(&item.id), by_parent, untracked_by_folder);
        }
        out.push(node);
    }
    out
}

fn execute_pending_restore(
    state: &mut State,
    mut pending: PendingRestore,
    op: Operation,
) -> Result<(), StoreError> {
    let fail = |error: io::Error| StoreError::io(op, None, &error);
    state.pending = Some(Pending::Restore(pending.clone()));
    state.disk.step("restore.plan.save").map_err(&fail)?;
    index::save(&state.disk, &state.index, state.pending.as_ref()).map_err(&fail)?;

    let target_index =
        run_restore_phases(&state.disk, &state.index, &mut pending).map_err(&fail)?;

    state.index = target_index;
    state.pending = None;
    state.disk.step("restore.finalize.save").map_err(&fail)?;
    if let Err(error) = index::save(&state.disk, &state.index, None) {
        state.pending = Some(Pending::Restore(pending));
        return Err(fail(error));
    }
    let _ = disk::empty_dir(&state.disk.tmp);
    let _ = disk::empty_dir(&state.disk.trash);
    state.hash_cache.clear();
    Ok(())
}

/// Idempotently rolls forward a `PendingRestore` from its recorded phase
/// (`vacate` -> `apply`). Called both during normal restore execution and
/// during startup crash recovery in `state::recover`.
pub(crate) fn run_restore_phases(
    disk: &Disk,
    current_index: &Index,
    pending: &mut PendingRestore,
) -> io::Result<Index> {
    let stage_dir = disk.tmp.join(&pending.stage_id);
    let target_index = index::index_from_entries(pending.target_items.clone())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;

    if pending.phase == RestorePhase::Vacate {
        let mut touched_dirs: BTreeSet<PathBuf> = BTreeSet::new();

        // 1. Move pre-restore tracked `.md` files into `.writer/trash/`.
        for entry in &pending.vacate {
            let abs = disk.abs(&entry.path);
            if disk::present(&abs)? == Some(entry.identity) {
                disk.step("restore.vacate.file")?;
                let trashed = disk.trash.join(new_id().to_string());
                fs::rename(&abs, &trashed)?;
                touched_dirs.insert(disk::parent(&abs).to_owned());
            }
        }

        // 2. Stage retained folders whose path changes into `.writer/tmp/<stageId>/<itemId>`.
        if !pending.retained_folders.is_empty() && !stage_dir.is_dir() {
            fs::create_dir_all(&stage_dir)?;
        }
        for folder in &pending.retained_folders {
            let abs = disk.abs(&folder.path);
            let staged = stage_dir.join(&folder.item_id);
            if disk::present(&abs)? == Some(folder.identity) {
                disk.step("restore.vacate.folder")?;
                fs::rename(&abs, &staged)?;
                touched_dirs.insert(disk::parent(&abs).to_owned());
                touched_dirs.insert(stage_dir.clone());
            }
        }

        // 3. Remove now-empty removed tracked folders bottom-up.
        for folder in &pending.remove_folders {
            let abs = disk.abs(&folder.path);
            if disk::present(&abs)? == Some(folder.identity) {
                disk.step("restore.vacate.rmdir")?;
                fs::remove_dir(&abs)?;
                touched_dirs.insert(disk::parent(&abs).to_owned());
            }
        }

        for dir in &touched_dirs {
            if dir.is_dir() {
                sync_dir(dir)?;
            }
        }

        pending.phase = RestorePhase::Apply;
        disk.step("restore.phase.apply")?;
        let next_pending = Pending::Restore(pending.clone());
        index::save(disk, current_index, Some(&next_pending))?;
    }

    // Phase `"apply"`: materialize target folders and document blobs.
    let commit_id = CommitId::parse(&pending.commit_id)
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
    let commit_obj = read_commit_obj(disk, &commit_id, Operation::RestoreCommit)
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
    let target_flat = flatten_commit_tree(&commit_obj.tree_hash, |hash| {
        read_tree_obj(disk, hash, Operation::RestoreCommit)
    })
    .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
    let blobs_by_id: HashMap<ItemId, BlobHash> = target_flat
        .into_iter()
        .filter_map(|item| item.blob.map(|b| (item.id, b)))
        .collect();

    let scope_root: Option<ItemId> = pending
        .item_id
        .as_deref()
        .map(|s| ItemId::parse(s).map_err(|_| io::Error::from(io::ErrorKind::InvalidData)))
        .transpose()?;

    apply_nodes(
        disk,
        &stage_dir,
        target_index.roots(),
        &mut Vec::new(),
        &blobs_by_id,
        scope_root.as_ref(),
        scope_root.is_none(),
    )?;

    Ok(target_index)
}

fn apply_nodes(
    disk: &Disk,
    stage_dir: &Path,
    nodes: &[Node<String>],
    prefix: &mut Vec<String>,
    blobs_by_id: &HashMap<ItemId, BlobHash>,
    scope_root: Option<&ItemId>,
    in_scope: bool,
) -> io::Result<()> {
    for node in nodes {
        prefix.push(node.data.clone());
        let active = in_scope || scope_root.is_some_and(|root| root == &node.id);
        let abs = disk.abs(prefix);
        match node.kind {
            ItemKind::Folder => {
                if active {
                    let staged = stage_dir.join(node.id.as_str());
                    if staged.is_dir() {
                        disk.step("restore.apply.folder")?;
                        fs::rename(&staged, &abs)?;
                        sync_dir(disk::parent(&abs))?;
                    } else if !abs.is_dir() {
                        disk.step("restore.apply.mkdir")?;
                        fs::create_dir(&abs)?;
                        sync_dir(disk::parent(&abs))?;
                    }
                }
                apply_nodes(
                    disk,
                    stage_dir,
                    &node.children,
                    prefix,
                    blobs_by_id,
                    scope_root,
                    active,
                )?;
            }
            ItemKind::Document => {
                if active {
                    let blob_hash = blobs_by_id
                        .get(&node.id)
                        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
                    let needs_write = match disk::read_stable(&abs) {
                        Ok(existing) => blob_hash_of(&existing) != *blob_hash,
                        Err(ReadFailure::Missing) => true,
                        Err(_) => true,
                    };
                    if needs_write {
                        let bytes = fs::read(blob_path(disk, blob_hash))?;
                        disk.step("restore.apply.file")?;
                        disk::write_atomic(disk, &abs, &bytes)?;
                    }
                }
            }
        }
        prefix.pop();
    }
    Ok(())
}

// --- Bulk History Export and Import (ADR 0015 copy command) ---

pub(crate) fn export_history(disk: &Disk) -> Result<HistoryDump, StoreError> {
    const OP: Operation = Operation::ExportHistory;
    let Some(head) = read_head(disk, OP)? else {
        return Ok(HistoryDump::default());
    };

    // Walk from HEAD back to root, then reverse into topological order.
    let mut chain: Vec<(CommitId, ParsedCommitObject, CommitStats)> = Vec::new();
    let mut cur = Some(head.clone());
    while let Some(cid) = cur {
        let obj = read_commit_obj(disk, &cid, OP)?;
        let stats = load_or_compute_stats(disk, &cid, &obj, OP)?;
        let parent = obj.parent_id.clone();
        chain.push((cid, obj, stats));
        cur = parent;
    }
    chain.reverse();

    let mut seen_trees: BTreeSet<TreeHash> = BTreeSet::new();
    let mut seen_blobs: BTreeSet<BlobHash> = BTreeSet::new();
    let mut commits = Vec::with_capacity(chain.len());

    for (idx, (id, obj, stats)) in chain.into_iter().enumerate() {
        collect_reachable_objects(
            &obj.tree_hash,
            &mut |hash| read_tree_obj(disk, hash, OP),
            &mut seen_trees,
            &mut seen_blobs,
        )?;
        commits.push(HistoryCommitDump {
            id,
            seq: (idx as u64) + 1,
            tree_hash: obj.tree_hash,
            parent_id: obj.parent_id,
            kind: obj.kind,
            message: obj.message,
            created_at: obj.created_at,
            stats,
        });
    }

    let mut trees = Vec::with_capacity(seen_trees.len());
    for hash in seen_trees {
        let raw = read_tree_raw(disk, &hash, OP)?;
        let canonical_json = String::from_utf8(raw)
            .map_err(|_| StoreError::internal(OP, Some(hash.as_str()), Cause::Corrupt))?;
        trees.push(HistoryTreeDump {
            hash,
            canonical_json,
        });
    }

    let mut blobs = Vec::with_capacity(seen_blobs.len());
    for hash in seen_blobs {
        let raw = read_blob_string(disk, &hash, OP)?;
        let markdown = Markdown::parse(raw)
            .map_err(|_| StoreError::internal(OP, Some(hash.as_str()), Cause::Corrupt))?;
        blobs.push(HistoryBlobDump { hash, markdown });
    }

    Ok(HistoryDump {
        head: Some(head),
        blobs,
        trees,
        commits,
    })
}

pub(crate) fn import_history(state: &mut State, dump: HistoryDump) -> Result<(), StoreError> {
    const OP: Operation = Operation::ImportHistory;
    state.ensure_clear_opt(OP, None)?;
    if read_head(&state.disk, OP)?.is_some() {
        return Err(StoreError::Conflict(Conflict::NonEmptyDestination));
    }
    let Some(head) = dump.head else {
        return Ok(());
    };

    for blob in &dump.blobs {
        let target = blob_path(&state.disk, &blob.hash);
        disk::write_object_noclobber(&state.disk, &target, blob.markdown.as_str().as_bytes())
            .map_err(|e| StoreError::io(OP, Some(blob.hash.as_str()), &e))?;
    }
    for tree in &dump.trees {
        let target = tree_path(&state.disk, &tree.hash);
        disk::write_object_noclobber(&state.disk, &target, tree.canonical_json.as_bytes())
            .map_err(|e| StoreError::io(OP, Some(tree.hash.as_str()), &e))?;
    }
    for commit in &dump.commits {
        let bytes = canonical_commit_json(
            &commit.created_at,
            commit.kind,
            commit.message.as_ref(),
            commit.parent_id.as_ref(),
            &commit.tree_hash,
        );
        let target = commit_path(&state.disk, &commit.id);
        disk::write_object_noclobber(&state.disk, &target, &bytes)
            .map_err(|e| StoreError::io(OP, Some(commit.id.as_str()), &e))?;

        let stats_bytes = encode_commit_stats_json(&commit.stats);
        let spath = stats_path(&state.disk, &commit.id);
        disk::write_object_noclobber(&state.disk, &spath, &stats_bytes)
            .map_err(|e| StoreError::io(OP, Some(commit.id.as_str()), &e))?;
    }

    if !state.disk.history.is_dir() {
        fs::create_dir_all(&state.disk.history)
            .map_err(|e| StoreError::io(OP, Some(head.as_str()), &e))?;
    }
    disk::write_atomic(
        &state.disk,
        &head_path(&state.disk),
        format!("{head}\n").as_bytes(),
    )
    .map_err(|e| StoreError::io(OP, Some(head.as_str()), &e))?;
    Ok(())
}
