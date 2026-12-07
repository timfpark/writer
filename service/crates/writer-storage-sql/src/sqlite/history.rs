//! Content-addressed history, sparse per-commit stats, and transactional
//! restore on SQLite (ADR 0015).

use std::collections::{BTreeMap, BTreeSet};

use sqlx::{Row, Sqlite, SqliteConnection, Transaction};
use writer_domain::{
    BlobHash, CommitCursor, CommitDelta, CommitDocument, CommitId, CommitKind, CommitListQuery,
    CommitMessage, CommitRecord, CommitStats, Conflict, CursorError, HistoryBlobDump,
    HistoryCommitDump, HistoryDump, HistoryTree, HistoryTreeDump, HistoryTreeEntry,
    ItemCommitStats, ItemId, ItemKind, Language, MAX_CONTENT_BYTES, MAX_DEPTH, MAX_ITEMS,
    MAX_PROGRESS_COMMITS, Markdown, Node, Page, Position, ProgressCommitInput, ProgressGroupBy,
    ProgressItemMeta, ProgressQuery, ProgressQueryError, ProgressReport, ProseCounts,
    RestoreOutcome, STATS_VERSION, Tree, TreeHash, Violation, WorkspaceHistoryStatus,
    WorkspaceItem, build_progress_report, compute_commit_stats, format_utc_rfc3339_millis,
    next_commit_timestamp, parse_utc_rfc3339_millis, resolve_page_limit,
};
use writer_storage::history::{
    BuiltTreeObject, FlattenedCommitItem, blob_hash_of, build_tree_objects, canonical_commit_json,
    canonical_tree_json, collect_reachable_objects, collect_tree_membership, commit_id_of,
    find_item_title_in_tree, flatten_commit_tree, parse_canonical_tree_json, tree_hash_of,
};
use writer_storage::{Cause, Operation, StoreError};

use super::workspace::{kind_from_str, kind_to_str, load_tree, renumber_siblings};
use super::{SqliteStore, db_err};

fn u64_to_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn i64_to_u64(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

async fn read_head_conn(
    conn: &mut SqliteConnection,
    op: Operation,
) -> Result<Option<CommitId>, StoreError> {
    let row = sqlx::query("SELECT commit_hash FROM history_head WHERE singleton = 1")
        .fetch_optional(conn)
        .await
        .map_err(|e| db_err(op, None, &e))?;
    let Some(row) = row else {
        return Ok(None);
    };
    let hash: Option<String> = row
        .try_get("commit_hash")
        .map_err(|e| db_err(op, None, &e))?;
    match hash {
        None => Ok(None),
        Some(raw) => CommitId::parse(&raw)
            .map(Some)
            .map_err(|_| StoreError::internal(op, None, Cause::Corrupt)),
    }
}

struct StoredCommitRow {
    id: CommitId,
    seq: i64,
    tree_hash: TreeHash,
    parent_id: Option<CommitId>,
    kind: CommitKind,
    message: Option<CommitMessage>,
    created_at: String,
    delta: CommitDelta,
}

async fn read_commit_row(
    conn: &mut SqliteConnection,
    id: &CommitId,
    op: Operation,
) -> Result<StoredCommitRow, StoreError> {
    let row = sqlx::query(
        "SELECT c.hash, c.seq, c.tree_hash, c.parent_hash, c.kind, c.message, c.created_at,
                s.words_added, s.words_removed, s.chars_added, s.chars_removed,
                s.total_words, s.total_chars
         FROM history_commits c
         JOIN history_commit_stats s ON s.commit_hash = c.hash
         WHERE c.hash = ?",
    )
    .bind(id.as_str())
    .fetch_optional(conn)
    .await
    .map_err(|e| db_err(op, Some(id.as_str()), &e))?
    .ok_or(StoreError::NotFound)?;

    decode_commit_row(&row, op)
}

fn decode_commit_row(
    row: &sqlx::sqlite::SqliteRow,
    op: Operation,
) -> Result<StoredCommitRow, StoreError> {
    let hash_str: String = row.try_get("hash").map_err(|e| db_err(op, None, &e))?;
    let id = CommitId::parse(&hash_str)
        .map_err(|_| StoreError::internal(op, Some(&hash_str), Cause::Corrupt))?;
    let seq: i64 = row
        .try_get("seq")
        .map_err(|e| db_err(op, Some(&hash_str), &e))?;
    let tree_str: String = row
        .try_get("tree_hash")
        .map_err(|e| db_err(op, Some(&hash_str), &e))?;
    let tree_hash = TreeHash::parse(&tree_str)
        .map_err(|_| StoreError::internal(op, Some(&hash_str), Cause::Corrupt))?;
    let parent_str: Option<String> = row
        .try_get("parent_hash")
        .map_err(|e| db_err(op, Some(&hash_str), &e))?;
    let parent_id = parent_str
        .as_deref()
        .map(CommitId::parse)
        .transpose()
        .map_err(|_| StoreError::internal(op, Some(&hash_str), Cause::Corrupt))?;
    let kind_str: String = row
        .try_get("kind")
        .map_err(|e| db_err(op, Some(&hash_str), &e))?;
    let kind = CommitKind::parse(&kind_str)
        .ok_or_else(|| StoreError::internal(op, Some(&hash_str), Cause::Corrupt))?;
    let message_str: Option<String> = row
        .try_get("message")
        .map_err(|e| db_err(op, Some(&hash_str), &e))?;
    let message = message_str
        .map(CommitMessage::parse)
        .transpose()
        .map_err(|_| StoreError::internal(op, Some(&hash_str), Cause::Corrupt))?;
    let created_at: String = row
        .try_get("created_at")
        .map_err(|e| db_err(op, Some(&hash_str), &e))?;
    let words_added: i64 = row
        .try_get("words_added")
        .map_err(|e| db_err(op, Some(&hash_str), &e))?;
    let words_removed: i64 = row
        .try_get("words_removed")
        .map_err(|e| db_err(op, Some(&hash_str), &e))?;
    let chars_added: i64 = row
        .try_get("chars_added")
        .map_err(|e| db_err(op, Some(&hash_str), &e))?;
    let chars_removed: i64 = row
        .try_get("chars_removed")
        .map_err(|e| db_err(op, Some(&hash_str), &e))?;
    let total_words: i64 = row
        .try_get("total_words")
        .map_err(|e| db_err(op, Some(&hash_str), &e))?;
    let total_chars: i64 = row
        .try_get("total_chars")
        .map_err(|e| db_err(op, Some(&hash_str), &e))?;

    Ok(StoredCommitRow {
        id,
        seq,
        tree_hash,
        parent_id,
        kind,
        message,
        created_at,
        delta: CommitDelta {
            words_added: i64_to_u64(words_added),
            words_removed: i64_to_u64(words_removed),
            chars_added: i64_to_u64(chars_added),
            chars_removed: i64_to_u64(chars_removed),
            total_words: i64_to_u64(total_words),
            total_chars: i64_to_u64(total_chars),
        },
    })
}

impl StoredCommitRow {
    fn into_record(self) -> CommitRecord {
        CommitRecord {
            id: self.id,
            parent_id: self.parent_id,
            tree_hash: self.tree_hash,
            kind: self.kind,
            message: self.message,
            created_at: self.created_at,
            stats: self.delta,
        }
    }
}

async fn read_tree_conn(
    conn: &mut SqliteConnection,
    hash: &TreeHash,
    op: Operation,
) -> Result<HistoryTree, StoreError> {
    let raw: String = sqlx::query_scalar("SELECT canonical_json FROM history_trees WHERE hash = ?")
        .bind(hash.as_str())
        .fetch_optional(conn)
        .await
        .map_err(|e| db_err(op, Some(hash.as_str()), &e))?
        .ok_or_else(|| StoreError::internal(op, Some(hash.as_str()), Cause::Corrupt))?;
    parse_canonical_tree_json(raw.as_bytes())
        .ok_or_else(|| StoreError::internal(op, Some(hash.as_str()), Cause::Corrupt))
}

async fn read_blob_conn(
    conn: &mut SqliteConnection,
    hash: &BlobHash,
    op: Operation,
) -> Result<String, StoreError> {
    sqlx::query_scalar("SELECT markdown FROM history_blobs WHERE hash = ?")
        .bind(hash.as_str())
        .fetch_optional(conn)
        .await
        .map_err(|e| db_err(op, Some(hash.as_str()), &e))?
        .ok_or_else(|| StoreError::internal(op, Some(hash.as_str()), Cause::Corrupt))
}

async fn load_commit_tree_flat(
    conn: &mut SqliteConnection,
    root_hash: &TreeHash,
    op: Operation,
) -> Result<Vec<FlattenedCommitItem>, StoreError> {
    // Iterative BFS to load every tree object reachable from root_hash into memory,
    // then flatten in exact pre-order using the shared helper.
    let mut trees: BTreeMap<TreeHash, HistoryTree> = BTreeMap::new();
    let mut queue = vec![root_hash.clone()];
    while let Some(hash) = queue.pop() {
        if trees.contains_key(&hash) {
            continue;
        }
        let tree = read_tree_conn(conn, &hash, op).await?;
        for entry in &tree.entries {
            if let HistoryTreeEntry::Folder { tree: child, .. } = entry
                && !trees.contains_key(child)
            {
                queue.push(child.clone());
            }
        }
        trees.insert(hash, tree);
    }
    flatten_commit_tree(root_hash, |hash| {
        trees
            .get(hash)
            .cloned()
            .ok_or_else(|| StoreError::internal(op, Some(hash.as_str()), Cause::Corrupt))
    })
}

enum WorkingReadMode {
    Strict,
    OmitUnreadable,
    CheckOnly,
}

struct WorkingBlobs {
    doc_blobs: BTreeMap<ItemId, BlobHash>,
    any_unreadable: bool,
}

/// Loads working `contents.blob_hash` without transferring `markdown` bodies
/// unless a row has an unpopulated `blob_hash`.
async fn load_working_blobs(
    conn: &mut SqliteConnection,
    op: Operation,
    mode: WorkingReadMode,
) -> Result<WorkingBlobs, StoreError> {
    let max_bytes = MAX_CONTENT_BYTES as i64;
    let rows = sqlx::query(
        "SELECT item_id, blob_hash,
                (length(CAST(markdown AS BLOB)) > ? OR instr(CAST(markdown AS BLOB), X'00') > 0) AS unreadable
         FROM contents",
    )
    .bind(max_bytes)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| db_err(op, None, &e))?;

    let mut doc_blobs: BTreeMap<ItemId, BlobHash> = BTreeMap::new();
    let mut unreadable_ids: Vec<ItemId> = Vec::new();
    let mut missing_hash_ids: Vec<ItemId> = Vec::new();

    for row in rows {
        let id_str: String = row.try_get("item_id").map_err(|e| db_err(op, None, &e))?;
        let id = ItemId::parse(&id_str)
            .map_err(|_| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
        let unreadable: i64 = row
            .try_get("unreadable")
            .map_err(|e| db_err(op, Some(&id_str), &e))?;
        if unreadable != 0 {
            if !matches!(mode, WorkingReadMode::CheckOnly) {
                tracing::warn!(%id, "working document is unreadable during history operation");
            }
            unreadable_ids.push(id);
            continue;
        }
        let hash_str: String = row
            .try_get("blob_hash")
            .map_err(|e| db_err(op, Some(&id_str), &e))?;
        if hash_str.is_empty() {
            missing_hash_ids.push(id);
        } else {
            let hash = BlobHash::parse(&hash_str)
                .map_err(|_| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
            doc_blobs.insert(id, hash);
        }
    }

    for id in missing_hash_ids {
        let markdown: String =
            sqlx::query_scalar("SELECT markdown FROM contents WHERE item_id = ?")
                .bind(id.as_str())
                .fetch_one(&mut *conn)
                .await
                .map_err(|e| db_err(op, Some(id.as_str()), &e))?;
        doc_blobs.insert(id, blob_hash_of(markdown.as_bytes()));
    }

    let any_unreadable = !unreadable_ids.is_empty();
    if any_unreadable && matches!(mode, WorkingReadMode::Strict) {
        return Err(StoreError::UnreadableContent {
            item_ids: unreadable_ids,
        });
    }

    Ok(WorkingBlobs {
        doc_blobs,
        any_unreadable,
    })
}

/// Pre-fetches only the changed tree frontier, needed blobs, and latest prior
/// sparse counts inside `tx`, then invokes the shared `writer_domain::compute_commit_stats`.
async fn compute_stats_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    old_root: Option<&TreeHash>,
    new_root: &TreeHash,
    new_trees: &[BuiltTreeObject],
    prior_total: ProseCounts,
    op: Operation,
) -> Result<CommitStats, StoreError> {
    if old_root == Some(new_root) {
        return Ok(CommitStats {
            stats_version: STATS_VERSION,
            delta: CommitDelta {
                words_added: 0,
                words_removed: 0,
                chars_added: 0,
                chars_removed: 0,
                total_words: prior_total.words,
                total_chars: prior_total.chars,
            },
            items: Vec::new(),
        });
    }

    let mut trees: BTreeMap<TreeHash, HistoryTree> = BTreeMap::new();
    for obj in new_trees {
        trees.insert(obj.hash.clone(), obj.tree.clone());
    }

    // Load only the changed frontier of old/new trees (skipping identical (id, tree_hash) folders).
    let mut old_folders: BTreeMap<ItemId, (TreeHash, usize)> = BTreeMap::new();
    let mut new_folders: BTreeMap<ItemId, (TreeHash, usize)> = BTreeMap::new();
    let mut old_docs: BTreeMap<ItemId, BlobHash> = BTreeMap::new();
    let mut new_docs: BTreeMap<ItemId, BlobHash> = BTreeMap::new();
    let mut old_unexp: BTreeSet<ItemId> = BTreeSet::new();
    let mut new_unexp: BTreeSet<ItemId> = BTreeSet::new();
    let mut frontier_items: BTreeSet<ItemId> = BTreeSet::new();

    async fn load_tree_cached(
        tx: &mut Transaction<'_, Sqlite>,
        trees: &mut BTreeMap<TreeHash, HistoryTree>,
        hash: &TreeHash,
        op: Operation,
    ) -> Result<HistoryTree, StoreError> {
        if let Some(t) = trees.get(hash) {
            return Ok(t.clone());
        }
        let t = read_tree_conn(tx, hash, op).await?;
        trees.insert(hash.clone(), t.clone());
        Ok(t)
    }

    if let Some(old_hash) = old_root {
        let t = load_tree_cached(tx, &mut trees, old_hash, op).await?;
        for entry in t.entries {
            match entry {
                HistoryTreeEntry::Folder { id, tree, .. } => {
                    frontier_items.insert(id.clone());
                    old_folders.insert(id.clone(), (tree, 1));
                    old_unexp.insert(id);
                }
                HistoryTreeEntry::Document { id, blob, .. } => {
                    frontier_items.insert(id.clone());
                    old_docs.insert(id, blob);
                }
            }
        }
    }
    {
        let t = load_tree_cached(tx, &mut trees, new_root, op).await?;
        for entry in t.entries {
            match entry {
                HistoryTreeEntry::Folder { id, tree, .. } => {
                    frontier_items.insert(id.clone());
                    new_folders.insert(id.clone(), (tree, 1));
                    new_unexp.insert(id);
                }
                HistoryTreeEntry::Document { id, blob, .. } => {
                    frontier_items.insert(id.clone());
                    new_docs.insert(id, blob);
                }
            }
        }
    }

    while !old_unexp.is_empty() || !new_unexp.is_empty() {
        let common = old_unexp.iter().find(|id| new_unexp.contains(*id)).cloned();
        if let Some(id) = common {
            old_unexp.remove(&id);
            new_unexp.remove(&id);
            let (oh, od) = old_folders[&id].clone();
            let (nh, nd) = new_folders[&id].clone();
            if oh == nh {
                continue;
            }
            for entry in load_tree_cached(tx, &mut trees, &oh, op).await?.entries {
                match entry {
                    HistoryTreeEntry::Folder { id, tree, .. } => {
                        frontier_items.insert(id.clone());
                        old_folders.insert(id.clone(), (tree, od + 1));
                        old_unexp.insert(id);
                    }
                    HistoryTreeEntry::Document { id, blob, .. } => {
                        frontier_items.insert(id.clone());
                        old_docs.insert(id, blob);
                    }
                }
            }
            for entry in load_tree_cached(tx, &mut trees, &nh, op).await?.entries {
                match entry {
                    HistoryTreeEntry::Folder { id, tree, .. } => {
                        frontier_items.insert(id.clone());
                        new_folders.insert(id.clone(), (tree, nd + 1));
                        new_unexp.insert(id);
                    }
                    HistoryTreeEntry::Document { id, blob, .. } => {
                        frontier_items.insert(id.clone());
                        new_docs.insert(id, blob);
                    }
                }
            }
            continue;
        }

        let next_new = new_unexp
            .iter()
            .min_by_key(|id| (new_folders[*id].1, (*id).clone()))
            .cloned();
        let next_old = old_unexp
            .iter()
            .min_by_key(|id| (old_folders[*id].1, (*id).clone()))
            .cloned();
        let expand_new = match (&next_new, &next_old) {
            (Some(n), Some(o)) => new_folders[n].1 <= old_folders[o].1,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => break,
        };
        if expand_new {
            let id = next_new.unwrap();
            new_unexp.remove(&id);
            let (nh, nd) = new_folders[&id].clone();
            for entry in load_tree_cached(tx, &mut trees, &nh, op).await?.entries {
                match entry {
                    HistoryTreeEntry::Folder { id, tree, .. } => {
                        frontier_items.insert(id.clone());
                        new_folders.insert(id.clone(), (tree, nd + 1));
                        new_unexp.insert(id);
                    }
                    HistoryTreeEntry::Document { id, blob, .. } => {
                        frontier_items.insert(id.clone());
                        new_docs.insert(id, blob);
                    }
                }
            }
        } else {
            let id = next_old.unwrap();
            old_unexp.remove(&id);
            let (oh, od) = old_folders[&id].clone();
            for entry in load_tree_cached(tx, &mut trees, &oh, op).await?.entries {
                match entry {
                    HistoryTreeEntry::Folder { id, tree, .. } => {
                        frontier_items.insert(id.clone());
                        old_folders.insert(id.clone(), (tree, od + 1));
                        old_unexp.insert(id);
                    }
                    HistoryTreeEntry::Document { id, blob, .. } => {
                        frontier_items.insert(id.clone());
                        old_docs.insert(id, blob);
                    }
                }
            }
        }
    }

    // Fetch latest prior sparse counts for frontier items via (item_id, seq DESC) index.
    let mut prior_counts: BTreeMap<ItemId, ProseCounts> = BTreeMap::new();
    if old_root.is_some() {
        for item_id in &frontier_items {
            let row = sqlx::query(
                "SELECT word_count, char_count
                 FROM history_commit_item_stats
                 WHERE item_id = ?
                 ORDER BY seq DESC
                 LIMIT 1",
            )
            .bind(item_id.as_str())
            .fetch_optional(&mut **tx)
            .await
            .map_err(|e| db_err(op, Some(item_id.as_str()), &e))?;
            if let Some(row) = row {
                let wc: i64 = row
                    .try_get("word_count")
                    .map_err(|e| db_err(op, Some(item_id.as_str()), &e))?;
                let cc: i64 = row
                    .try_get("char_count")
                    .map_err(|e| db_err(op, Some(item_id.as_str()), &e))?;
                prior_counts.insert(
                    item_id.clone(),
                    ProseCounts {
                        words: i64_to_u64(wc),
                        chars: i64_to_u64(cc),
                    },
                );
            }
        }
    }

    // Fetch only blobs needed for created or modified documents (or missing prior counts).
    let mut needed_blobs: BTreeSet<BlobHash> = BTreeSet::new();
    let all_docs: BTreeSet<&ItemId> = old_docs.keys().chain(new_docs.keys()).collect();
    for doc_id in all_docs {
        match (old_docs.get(doc_id), new_docs.get(doc_id)) {
            (None, Some(nb)) => {
                needed_blobs.insert(nb.clone());
            }
            (Some(ob), None) => {
                if !prior_counts.contains_key(doc_id) {
                    needed_blobs.insert(ob.clone());
                }
            }
            (Some(ob), Some(nb)) if ob != nb => {
                needed_blobs.insert(ob.clone());
                needed_blobs.insert(nb.clone());
            }
            (Some(_), Some(nb)) => {
                if !prior_counts.contains_key(doc_id) {
                    needed_blobs.insert(nb.clone());
                }
            }
            (None, None) => {}
        }
    }

    let mut blobs: BTreeMap<BlobHash, String> = BTreeMap::new();
    for hash in needed_blobs {
        let text = read_blob_conn(tx, &hash, op).await?;
        blobs.insert(hash, text);
    }

    compute_commit_stats(
        old_root,
        new_root,
        prior_total,
        |h| {
            trees
                .get(h)
                .cloned()
                .ok_or_else(|| StoreError::internal(op, Some(h.as_str()), Cause::Corrupt))
        },
        |h| {
            blobs
                .get(h)
                .cloned()
                .ok_or_else(|| StoreError::internal(op, Some(h.as_str()), Cause::Corrupt))
        },
        |id| Ok(prior_counts.get(id).copied()),
    )
}

async fn persist_commit_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    op: Operation,
    kind: CommitKind,
    message: Option<CommitMessage>,
    tree: &Tree<()>,
    doc_blobs: &BTreeMap<ItemId, BlobHash>,
    parent: Option<&StoredCommitRow>,
) -> Result<CommitRecord, StoreError> {
    let (root_tree_hash, tree_objects) = build_tree_objects(tree, doc_blobs);

    // 1. Insert missing blobs into `history_blobs` directly from `contents`.
    let mut inserted_blobs: BTreeSet<&BlobHash> = BTreeSet::new();
    for (doc_id, hash) in doc_blobs {
        if !inserted_blobs.insert(hash) {
            continue;
        }
        let exists: Option<i64> = sqlx::query_scalar("SELECT 1 FROM history_blobs WHERE hash = ?")
            .bind(hash.as_str())
            .fetch_optional(&mut **tx)
            .await
            .map_err(|e| db_err(op, Some(hash.as_str()), &e))?;
        if exists.is_some() {
            continue;
        }
        sqlx::query(
            "INSERT OR IGNORE INTO history_blobs (hash, markdown)
             SELECT ?, markdown FROM contents WHERE item_id = ?",
        )
        .bind(hash.as_str())
        .bind(doc_id.as_str())
        .execute(&mut **tx)
        .await
        .map_err(|e| db_err(op, Some(hash.as_str()), &e))?;
    }

    // 2. Insert missing trees into `history_trees`.
    for obj in &tree_objects {
        let json_str = std::str::from_utf8(&obj.canonical_json)
            .map_err(|_| StoreError::internal(op, Some(obj.hash.as_str()), Cause::Corrupt))?;
        sqlx::query("INSERT OR IGNORE INTO history_trees (hash, canonical_json) VALUES (?, ?)")
            .bind(obj.hash.as_str())
            .bind(json_str)
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(op, Some(obj.hash.as_str()), &e))?;
    }

    // 3. Build and insert the canonical commit.
    let parent_created_at = parent.map(|p| p.created_at.as_str());
    let created_at = next_commit_timestamp(parent_created_at);
    let parent_id = parent.map(|p| p.id.clone());
    let next_seq = parent.map_or(1, |p| p.seq + 1);
    let commit_bytes = canonical_commit_json(
        &created_at,
        kind,
        message.as_ref(),
        parent_id.as_ref(),
        &root_tree_hash,
    );
    let commit_id = commit_id_of(&commit_bytes);

    sqlx::query(
        "INSERT INTO history_commits (hash, seq, tree_hash, parent_hash, kind, message, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(commit_id.as_str())
    .bind(next_seq)
    .bind(root_tree_hash.as_str())
    .bind(parent_id.as_ref().map(CommitId::as_str))
    .bind(kind.as_str())
    .bind(message.as_ref().map(CommitMessage::as_str))
    .bind(&created_at)
    .execute(&mut **tx)
    .await
    .map_err(|e| db_err(op, Some(commit_id.as_str()), &e))?;

    // 4. Compute and insert sparse derived stats.
    let prior_total = parent.map_or(ProseCounts::default(), |p| ProseCounts {
        words: p.delta.total_words,
        chars: p.delta.total_chars,
    });
    let stats = compute_stats_in_tx(
        tx,
        parent.map(|p| &p.tree_hash),
        &root_tree_hash,
        &tree_objects,
        prior_total,
        op,
    )
    .await?;

    insert_commit_stats_in_tx(tx, &commit_id, next_seq, &stats, op).await?;

    // 5. Advance `history_head`.
    sqlx::query(
        "INSERT INTO history_head (singleton, commit_hash) VALUES (1, ?)
         ON CONFLICT(singleton) DO UPDATE SET commit_hash = excluded.commit_hash",
    )
    .bind(commit_id.as_str())
    .execute(&mut **tx)
    .await
    .map_err(|e| db_err(op, Some(commit_id.as_str()), &e))?;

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

async fn insert_commit_stats_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    commit_id: &CommitId,
    seq: i64,
    stats: &CommitStats,
    op: Operation,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO history_commit_stats
            (commit_hash, stats_version, words_added, words_removed, chars_added, chars_removed, total_words, total_chars)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(commit_id.as_str())
    .bind(i64::from(stats.stats_version))
    .bind(u64_to_i64(stats.delta.words_added))
    .bind(u64_to_i64(stats.delta.words_removed))
    .bind(u64_to_i64(stats.delta.chars_added))
    .bind(u64_to_i64(stats.delta.chars_removed))
    .bind(u64_to_i64(stats.delta.total_words))
    .bind(u64_to_i64(stats.delta.total_chars))
    .execute(&mut **tx)
    .await
    .map_err(|e| db_err(op, Some(commit_id.as_str()), &e))?;

    for item in &stats.items {
        sqlx::query(
            "INSERT INTO history_commit_item_stats
                (commit_hash, seq, item_id, kind, words_added, words_removed, chars_added, chars_removed, word_count, char_count)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(commit_id.as_str())
        .bind(seq)
        .bind(item.item_id.as_str())
        .bind(kind_to_str(item.kind))
        .bind(u64_to_i64(item.words_added))
        .bind(u64_to_i64(item.words_removed))
        .bind(u64_to_i64(item.chars_added))
        .bind(u64_to_i64(item.chars_removed))
        .bind(u64_to_i64(item.word_count))
        .bind(u64_to_i64(item.char_count))
        .execute(&mut **tx)
        .await
        .map_err(|e| db_err(op, Some(commit_id.as_str()), &e))?;
    }
    Ok(())
}

async fn pre_restore_safety_snapshot_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    tree: &Tree<()>,
    op: Operation,
) -> Result<Option<CommitId>, StoreError> {
    let working = load_working_blobs(tx, op, WorkingReadMode::OmitUnreadable).await?;
    let head_id = read_head_conn(tx, op).await?;
    let parent = match head_id {
        Some(id) => Some(read_commit_row(tx, &id, op).await?),
        None => None,
    };

    let (working_tree_hash, _) = build_tree_objects(tree, &working.doc_blobs);
    let empty_tree_hash = tree_hash_of(&canonical_tree_json(&HistoryTree::default()));
    match &parent {
        None if working_tree_hash == empty_tree_hash => return Ok(None),
        Some(head) if head.tree_hash == working_tree_hash => return Ok(None),
        _ => {}
    }

    let record = persist_commit_in_tx(
        tx,
        op,
        CommitKind::Snapshot,
        None,
        tree,
        &working.doc_blobs,
        parent.as_ref(),
    )
    .await?;
    Ok(Some(record.id))
}

fn subtree_height(nodes: &[Node<()>]) -> usize {
    nodes
        .iter()
        .map(|n| 1 + subtree_height(&n.children))
        .max()
        .unwrap_or(0)
}

fn build_recovery_subtree(
    root_item: &FlattenedCommitItem,
    by_parent: &BTreeMap<Option<ItemId>, Vec<&FlattenedCommitItem>>,
    existing_tree: &Tree<()>,
) -> Node<()> {
    let mut node = Node::new(
        root_item.id.clone(),
        root_item.kind,
        root_item.title.clone(),
        (),
    );
    if let Some(lang) = root_item.language {
        node = node.with_language(lang);
    }
    if root_item.kind == ItemKind::Folder
        && let Some(children) = by_parent.get(&Some(root_item.id.clone()))
    {
        for child in children {
            if existing_tree.find(&child.id, ItemKind::Folder).is_ok()
                || existing_tree.find(&child.id, ItemKind::Document).is_ok()
            {
                continue;
            }
            node.children
                .push(build_recovery_subtree(child, by_parent, existing_tree));
        }
    }
    node
}

async fn insert_recovered_subtree(
    tx: &mut Transaction<'_, Sqlite>,
    node: &Node<()>,
    parent_id: Option<&ItemId>,
    position: i64,
    blobs_by_id: &BTreeMap<ItemId, BlobHash>,
    op: Operation,
) -> Result<(), StoreError> {
    let lang_str =
        (node.kind == ItemKind::Document).then(|| node.language.unwrap_or_default().as_str());
    sqlx::query(
        "INSERT INTO items (id, kind, parent_id, position, title, language)
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(node.id.as_str())
    .bind(kind_to_str(node.kind))
    .bind(parent_id.map(ItemId::as_str))
    .bind(position)
    .bind(node.title.as_str())
    .bind(lang_str)
    .execute(&mut **tx)
    .await
    .map_err(|e| db_err(op, Some(node.id.as_str()), &e))?;

    match node.kind {
        ItemKind::Document => {
            let blob_hash = blobs_by_id
                .get(&node.id)
                .ok_or_else(|| StoreError::internal(op, Some(node.id.as_str()), Cause::Corrupt))?;
            let markdown = read_blob_conn(tx, blob_hash, op).await?;
            let rev = blob_hash.revision();
            sqlx::query(
                "INSERT INTO contents (item_id, markdown, revision, blob_hash)
                 VALUES (?, ?, ?, ?)",
            )
            .bind(node.id.as_str())
            .bind(&markdown)
            .bind(rev.as_str())
            .bind(blob_hash.as_str())
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(op, Some(node.id.as_str()), &e))?;
        }
        ItemKind::Folder => {
            for (idx, child) in node.children.iter().enumerate() {
                Box::pin(insert_recovered_subtree(
                    tx,
                    child,
                    Some(&node.id),
                    i64::try_from(idx).unwrap_or(i64::MAX),
                    blobs_by_id,
                    op,
                ))
                .await?;
            }
        }
    }
    Ok(())
}

// --- Public `SqliteStore` history operations ---

impl SqliteStore {
    pub(crate) async fn workspace_with_history_impl(
        &self,
    ) -> Result<(Vec<WorkspaceItem>, WorkspaceHistoryStatus), StoreError> {
        const OP: Operation = Operation::WorkspaceWithHistory;
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| db_err(OP, None, &e))?;

        let tree = load_tree(&mut conn, OP).await?;
        let items = tree.items();
        let head = read_head_conn(&mut conn, OP).await?;

        let latest_manual = sqlx::query(
            "SELECT hash, tree_hash FROM history_commits
             WHERE kind = 'commit'
             ORDER BY seq DESC
             LIMIT 1",
        )
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| db_err(OP, None, &e))?;

        let (latest_manual_commit_id, manual_tree_hash) = match latest_manual {
            None => (None, None),
            Some(row) => {
                let id_str: String = row.try_get("hash").map_err(|e| db_err(OP, None, &e))?;
                let tree_str: String = row
                    .try_get("tree_hash")
                    .map_err(|e| db_err(OP, Some(&id_str), &e))?;
                let cid = CommitId::parse(&id_str)
                    .map_err(|_| StoreError::internal(OP, Some(&id_str), Cause::Corrupt))?;
                let th = TreeHash::parse(&tree_str)
                    .map_err(|_| StoreError::internal(OP, Some(&id_str), Cause::Corrupt))?;
                (Some(cid), Some(th))
            }
        };

        let has_uncommitted_changes = match manual_tree_hash {
            None => !tree.is_empty(),
            Some(manual_hash) => {
                let working = load_working_blobs(&mut conn, OP, WorkingReadMode::CheckOnly).await?;
                if working.any_unreadable {
                    true
                } else {
                    let (working_hash, _) = build_tree_objects(&tree, &working.doc_blobs);
                    working_hash != manual_hash
                }
            }
        };

        Ok((
            items,
            WorkspaceHistoryStatus {
                head_commit_id: head,
                latest_manual_commit_id,
                has_uncommitted_changes,
            },
        ))
    }

    pub(crate) async fn create_commit_impl(
        &self,
        message: Option<CommitMessage>,
    ) -> Result<CommitRecord, StoreError> {
        const OP: Operation = Operation::CreateCommit;
        let mut tx = self.begin_write(OP, None).await?;

        let tree = load_tree(&mut tx, OP).await?;
        let working = load_working_blobs(&mut tx, OP, WorkingReadMode::Strict).await?;
        let head_id = read_head_conn(&mut tx, OP).await?;
        let parent = match head_id {
            Some(id) => Some(read_commit_row(&mut tx, &id, OP).await?),
            None => None,
        };

        let (working_tree_hash, _) = build_tree_objects(&tree, &working.doc_blobs);
        match &parent {
            None if tree.is_empty() => {
                return Err(StoreError::Conflict(Conflict::NothingToCommit));
            }
            Some(head)
                if head.kind == CommitKind::Commit && head.tree_hash == working_tree_hash =>
            {
                return Err(StoreError::Conflict(Conflict::NothingToCommit));
            }
            _ => {}
        }

        let record = persist_commit_in_tx(
            &mut tx,
            OP,
            CommitKind::Commit,
            message,
            &tree,
            &working.doc_blobs,
            parent.as_ref(),
        )
        .await?;
        tx.commit(OP, Some(record.id.as_str())).await?;
        Ok(record)
    }

    pub(crate) async fn create_snapshot_impl(&self) -> Result<Option<CommitRecord>, StoreError> {
        const OP: Operation = Operation::CreateSnapshot;
        let mut tx = self.begin_write(OP, None).await?;

        let tree = load_tree(&mut tx, OP).await?;
        let working = load_working_blobs(&mut tx, OP, WorkingReadMode::Strict).await?;
        let head_id = read_head_conn(&mut tx, OP).await?;
        let parent = match head_id {
            Some(id) => Some(read_commit_row(&mut tx, &id, OP).await?),
            None => None,
        };

        let (working_tree_hash, _) = build_tree_objects(&tree, &working.doc_blobs);
        match &parent {
            None if tree.is_empty() => {
                tx.commit(OP, None).await?;
                return Ok(None);
            }
            Some(head) if head.tree_hash == working_tree_hash => {
                tx.commit(OP, None).await?;
                return Ok(None);
            }
            _ => {}
        }

        let record = persist_commit_in_tx(
            &mut tx,
            OP,
            CommitKind::Snapshot,
            None,
            &tree,
            &working.doc_blobs,
            parent.as_ref(),
        )
        .await?;
        tx.commit(OP, Some(record.id.as_str())).await?;
        Ok(Some(record))
    }

    pub(crate) async fn list_commits_impl(
        &self,
        query: CommitListQuery,
    ) -> Result<Page<CommitRecord>, StoreError> {
        const OP: Operation = Operation::ListCommits;
        self.ensure_stats_up_to_date(OP).await?;
        let limit = resolve_page_limit(query.limit)?;
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| db_err(OP, None, &e))?;

        let max_seq: Option<i64> = match query.cursor.as_deref() {
            Some(raw) => {
                let decoded = CommitCursor::decode(raw, query.kind, query.item_id.as_ref())?;
                let seq: Option<i64> =
                    sqlx::query_scalar("SELECT seq FROM history_commits WHERE hash = ?")
                        .bind(decoded.commit_id.as_str())
                        .fetch_optional(&mut *conn)
                        .await
                        .map_err(|e| db_err(OP, Some(decoded.commit_id.as_str()), &e))?;
                let seq = seq.ok_or(StoreError::InvalidCursor(CursorError::InvalidCursor))?;
                Some(seq)
            }
            None => None,
        };

        let fetch_limit = (limit as i64) + 1;
        let kind_filter = query.kind.map(CommitKind::as_str);

        let rows = if let Some(ref item_id) = query.item_id {
            sqlx::query(
                "SELECT c.hash, c.seq, c.tree_hash, c.parent_hash, c.kind, c.message, c.created_at,
                        s.words_added, s.words_removed, s.chars_added, s.chars_removed,
                        s.total_words, s.total_chars
                 FROM history_commit_item_stats i
                 JOIN history_commits c ON c.hash = i.commit_hash
                 JOIN history_commit_stats s ON s.commit_hash = c.hash
                 WHERE i.item_id = ?
                   AND (? IS NULL OR i.seq <= ?)
                   AND (? IS NULL OR c.kind = ?)
                 ORDER BY i.seq DESC
                 LIMIT ?",
            )
            .bind(item_id.as_str())
            .bind(max_seq)
            .bind(max_seq)
            .bind(kind_filter)
            .bind(kind_filter)
            .bind(fetch_limit)
            .fetch_all(&mut *conn)
            .await
            .map_err(|e| db_err(OP, None, &e))?
        } else {
            sqlx::query(
                "SELECT c.hash, c.seq, c.tree_hash, c.parent_hash, c.kind, c.message, c.created_at,
                        s.words_added, s.words_removed, s.chars_added, s.chars_removed,
                        s.total_words, s.total_chars
                 FROM history_commits c
                 JOIN history_commit_stats s ON s.commit_hash = c.hash
                 WHERE (? IS NULL OR c.seq <= ?)
                   AND (? IS NULL OR c.kind = ?)
                 ORDER BY c.seq DESC
                 LIMIT ?",
            )
            .bind(max_seq)
            .bind(max_seq)
            .bind(kind_filter)
            .bind(kind_filter)
            .bind(fetch_limit)
            .fetch_all(&mut *conn)
            .await
            .map_err(|e| db_err(OP, None, &e))?
        };

        let mut records = Vec::with_capacity(rows.len());
        for row in rows {
            records.push(decode_commit_row(&row, OP)?.into_record());
        }

        let next_cursor = if records.len() > limit {
            let boundary = records.pop().expect("len > limit");
            Some(
                CommitCursor {
                    commit_id: boundary.id,
                    kind: query.kind,
                    item_id: query.item_id,
                }
                .encode(),
            )
        } else {
            None
        };

        Ok(Page {
            items: records,
            next_cursor,
        })
    }

    pub(crate) async fn commit_impl(&self, id: CommitId) -> Result<CommitRecord, StoreError> {
        const OP: Operation = Operation::GetCommit;
        self.ensure_stats_up_to_date(OP).await?;
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
        Ok(read_commit_row(&mut conn, &id, OP).await?.into_record())
    }

    pub(crate) async fn commit_tree_impl(
        &self,
        id: CommitId,
    ) -> Result<Vec<WorkspaceItem>, StoreError> {
        const OP: Operation = Operation::GetCommitTree;
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
        let row = read_commit_row(&mut conn, &id, OP).await?;
        let flat = load_commit_tree_flat(&mut conn, &row.tree_hash, OP).await?;
        Ok(flat
            .into_iter()
            .map(FlattenedCommitItem::into_workspace_item)
            .collect())
    }

    pub(crate) async fn commit_document_impl(
        &self,
        commit_id: CommitId,
        doc_id: ItemId,
    ) -> Result<CommitDocument, StoreError> {
        const OP: Operation = Operation::GetCommitDocument;
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?;
        let row = read_commit_row(&mut conn, &commit_id, OP).await?;
        let flat = load_commit_tree_flat(&mut conn, &row.tree_hash, OP).await?;
        let item = flat
            .into_iter()
            .find(|i| i.id == doc_id && i.kind == ItemKind::Document)
            .ok_or(StoreError::NotFound)?;
        let blob_hash = item
            .blob
            .ok_or_else(|| StoreError::internal(OP, Some(doc_id.as_str()), Cause::Corrupt))?;
        let raw = read_blob_conn(&mut conn, &blob_hash, OP).await?;
        let markdown = Markdown::parse(raw)
            .map_err(|_| StoreError::internal(OP, Some(doc_id.as_str()), Cause::Corrupt))?;
        Ok(CommitDocument {
            id: item.id,
            commit_id,
            title: item.title,
            language: item.language.unwrap_or_default(),
            markdown,
        })
    }

    pub(crate) async fn commit_stats_impl(&self, id: CommitId) -> Result<CommitStats, StoreError> {
        const OP: Operation = Operation::GetCommitStats;
        self.ensure_stats_up_to_date(OP).await?;
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
        read_commit_stats_conn(&mut conn, &id, OP).await
    }

    /// Recomputes and persists any missing or outdated (`stats_version != STATS_VERSION`)
    /// per-commit stats in topological `seq` order inside one write transaction (ADR 0015).
    async fn ensure_stats_up_to_date(&self, op: Operation) -> Result<(), StoreError> {
        let expected_version = i64::from(STATS_VERSION);
        {
            let mut conn = self
                .pool
                .acquire()
                .await
                .map_err(|e| db_err(op, None, &e))?;
            let missing_seq: Option<i64> = sqlx::query_scalar(
                "SELECT MIN(c.seq)
                 FROM history_commits c
                 LEFT JOIN history_commit_stats s ON s.commit_hash = c.hash
                 WHERE s.commit_hash IS NULL OR s.stats_version != ?",
            )
            .bind(expected_version)
            .fetch_one(&mut *conn)
            .await
            .map_err(|e| db_err(op, None, &e))?;
            if missing_seq.is_none() {
                return Ok(());
            }
        }

        let mut tx = self.begin_write(op, None).await?;
        let first_bad_seq: Option<i64> = sqlx::query_scalar(
            "SELECT MIN(c.seq)
             FROM history_commits c
             LEFT JOIN history_commit_stats s ON s.commit_hash = c.hash
             WHERE s.commit_hash IS NULL OR s.stats_version != ?",
        )
        .bind(expected_version)
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| db_err(op, None, &e))?;

        let Some(first_bad_seq) = first_bad_seq else {
            tx.commit(op, None).await?;
            return Ok(());
        };

        // Load prior commit state immediately before `first_bad_seq`, if any.
        let prior_row = sqlx::query(
            "SELECT c.tree_hash, s.total_words, s.total_chars
             FROM history_commits c
             JOIN history_commit_stats s ON s.commit_hash = c.hash
             WHERE c.seq < ?
             ORDER BY c.seq DESC
             LIMIT 1",
        )
        .bind(first_bad_seq)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| db_err(op, None, &e))?;

        let (mut prev_tree, mut prev_total) = match prior_row {
            None => (None, ProseCounts::default()),
            Some(row) => {
                let th_str: String = row.try_get("tree_hash").map_err(|e| db_err(op, None, &e))?;
                let th = TreeHash::parse(&th_str)
                    .map_err(|_| StoreError::internal(op, Some(&th_str), Cause::Corrupt))?;
                let tw: i64 = row
                    .try_get("total_words")
                    .map_err(|e| db_err(op, None, &e))?;
                let tc: i64 = row
                    .try_get("total_chars")
                    .map_err(|e| db_err(op, None, &e))?;
                (
                    Some(th),
                    ProseCounts {
                        words: i64_to_u64(tw),
                        chars: i64_to_u64(tc),
                    },
                )
            }
        };

        // Clear all stale stats from `first_bad_seq` onward so `ORDER BY seq DESC LIMIT 1`
        // inside `compute_stats_in_tx` reads strictly prior clean stats.
        sqlx::query("DELETE FROM history_commit_item_stats WHERE seq >= ?")
            .bind(first_bad_seq)
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(op, None, &e))?;
        sqlx::query(
            "DELETE FROM history_commit_stats
             WHERE commit_hash IN (SELECT hash FROM history_commits WHERE seq >= ?)",
        )
        .bind(first_bad_seq)
        .execute(&mut **tx)
        .await
        .map_err(|e| db_err(op, None, &e))?;

        let rows = sqlx::query(
            "SELECT hash, seq, tree_hash
             FROM history_commits
             WHERE seq >= ?
             ORDER BY seq ASC",
        )
        .bind(first_bad_seq)
        .fetch_all(&mut **tx)
        .await
        .map_err(|e| db_err(op, None, &e))?;

        for row in rows {
            let hash_str: String = row.try_get("hash").map_err(|e| db_err(op, None, &e))?;
            let cid = CommitId::parse(&hash_str)
                .map_err(|_| StoreError::internal(op, Some(&hash_str), Cause::Corrupt))?;
            let seq: i64 = row
                .try_get("seq")
                .map_err(|e| db_err(op, Some(&hash_str), &e))?;
            let th_str: String = row
                .try_get("tree_hash")
                .map_err(|e| db_err(op, Some(&hash_str), &e))?;
            let th = TreeHash::parse(&th_str)
                .map_err(|_| StoreError::internal(op, Some(&hash_str), Cause::Corrupt))?;

            let stats =
                compute_stats_in_tx(&mut tx, prev_tree.as_ref(), &th, &[], prev_total, op).await?;
            insert_commit_stats_in_tx(&mut tx, &cid, seq, &stats, op).await?;

            prev_total = ProseCounts {
                words: stats.delta.total_words,
                chars: stats.delta.total_chars,
            };
            prev_tree = Some(th);
        }

        tx.commit(op, None).await?;
        Ok(())
    }

    pub(crate) async fn progress_impl(
        &self,
        query: ProgressQuery,
    ) -> Result<ProgressReport, StoreError> {
        const OP: Operation = Operation::GetProgress;
        self.ensure_stats_up_to_date(OP).await?;

        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| db_err(OP, query.item_id.as_ref().map(ItemId::as_str), &e))?;

        let working_items = load_tree(&mut conn, OP).await?.items();
        let working_map: BTreeMap<ItemId, &WorkspaceItem> = working_items
            .iter()
            .map(|item| (item.id.clone(), item))
            .collect();

        let from_str = format_utc_rfc3339_millis(query.from_ms);
        let to_str = format_utc_rfc3339_millis(query.to_ms);

        let mut tree_cache: BTreeMap<TreeHash, HistoryTree> = BTreeMap::new();
        let mut commit_tree_cache: BTreeMap<CommitId, TreeHash> = BTreeMap::new();

        async fn load_tree_cached_conn(
            conn: &mut SqliteConnection,
            cache: &mut BTreeMap<TreeHash, HistoryTree>,
            hash: &TreeHash,
            op: Operation,
        ) -> Result<(), StoreError> {
            let mut stack = vec![hash.clone()];
            while let Some(cur) = stack.pop() {
                if cache.contains_key(&cur) {
                    continue;
                }
                let tree = read_tree_conn(conn, &cur, op).await?;
                for entry in &tree.entries {
                    if let HistoryTreeEntry::Folder { tree: child, .. } = entry
                        && !cache.contains_key(child)
                    {
                        stack.push(child.clone());
                    }
                }
                cache.insert(cur, tree);
            }
            Ok(())
        }

        async fn load_commit_tree_hash_conn(
            conn: &mut SqliteConnection,
            cache: &mut BTreeMap<CommitId, TreeHash>,
            cid: &CommitId,
            op: Operation,
        ) -> Result<TreeHash, StoreError> {
            if let Some(th) = cache.get(cid) {
                return Ok(th.clone());
            }
            let raw: String =
                sqlx::query_scalar("SELECT tree_hash FROM history_commits WHERE hash = ?")
                    .bind(cid.as_str())
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(|e| db_err(op, Some(cid.as_str()), &e))?
                    .ok_or_else(|| StoreError::internal(op, Some(cid.as_str()), Cause::Corrupt))?;
            let th = TreeHash::parse(&raw)
                .map_err(|_| StoreError::internal(op, Some(cid.as_str()), Cause::Corrupt))?;
            cache.insert(cid.clone(), th.clone());
            Ok(th)
        }

        let mut commits_in_range: Vec<ProgressCommitInput> = Vec::new();
        let mut last_commit_for_item: BTreeMap<ItemId, (TreeHash, Option<CommitId>)> =
            BTreeMap::new();
        let baseline: ProseCounts;

        if let Some(ref target_id) = query.item_id {
            let history_kind_str: Option<String> = sqlx::query_scalar(
                "SELECT kind FROM history_commit_item_stats WHERE item_id = ? LIMIT 1",
            )
            .bind(target_id.as_str())
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| db_err(OP, Some(target_id.as_str()), &e))?;

            if !working_map.contains_key(target_id) && history_kind_str.is_none() {
                return Err(StoreError::NotFound);
            }

            let base_row = sqlx::query(
                "SELECT i.word_count, i.char_count
                 FROM history_commit_item_stats i
                 JOIN history_commits c ON c.hash = i.commit_hash
                 WHERE i.item_id = ? AND c.created_at < ?
                 ORDER BY i.seq DESC
                 LIMIT 1",
            )
            .bind(target_id.as_str())
            .bind(&from_str)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| db_err(OP, Some(target_id.as_str()), &e))?;

            baseline = match base_row {
                None => ProseCounts::default(),
                Some(row) => ProseCounts {
                    words: i64_to_u64(
                        row.try_get("word_count")
                            .map_err(|e| db_err(OP, Some(target_id.as_str()), &e))?,
                    ),
                    chars: i64_to_u64(
                        row.try_get("char_count")
                            .map_err(|e| db_err(OP, Some(target_id.as_str()), &e))?,
                    ),
                },
            };

            let rows = sqlx::query(
                "SELECT c.hash, c.seq, c.tree_hash, c.parent_hash, c.kind, c.message, c.created_at,
                        i.kind AS item_kind, i.words_added, i.words_removed,
                        i.chars_added, i.chars_removed, i.word_count, i.char_count
                 FROM history_commit_item_stats i
                 JOIN history_commits c ON c.hash = i.commit_hash
                 WHERE i.item_id = ? AND c.created_at >= ? AND c.created_at <= ?
                 ORDER BY i.seq ASC",
            )
            .bind(target_id.as_str())
            .bind(&from_str)
            .bind(&to_str)
            .fetch_all(&mut *conn)
            .await
            .map_err(|e| db_err(OP, Some(target_id.as_str()), &e))?;

            if query.group_by == ProgressGroupBy::Commit && rows.len() > MAX_PROGRESS_COMMITS {
                return Err(StoreError::InvalidProgressQuery(
                    ProgressQueryError::RangeTooLarge,
                ));
            }

            for row in rows {
                let hash_str: String = row.try_get("hash").map_err(|e| db_err(OP, None, &e))?;
                let cid = CommitId::parse(&hash_str)
                    .map_err(|_| StoreError::internal(OP, Some(&hash_str), Cause::Corrupt))?;
                let tree_str: String = row
                    .try_get("tree_hash")
                    .map_err(|e| db_err(OP, Some(&hash_str), &e))?;
                let tree_hash = TreeHash::parse(&tree_str)
                    .map_err(|_| StoreError::internal(OP, Some(&hash_str), Cause::Corrupt))?;
                commit_tree_cache.insert(cid.clone(), tree_hash.clone());
                let parent_str: Option<String> = row
                    .try_get("parent_hash")
                    .map_err(|e| db_err(OP, Some(&hash_str), &e))?;
                let parent_id = parent_str
                    .as_deref()
                    .map(CommitId::parse)
                    .transpose()
                    .map_err(|_| StoreError::internal(OP, Some(&hash_str), Cause::Corrupt))?;
                let kind_str: String = row
                    .try_get("kind")
                    .map_err(|e| db_err(OP, Some(&hash_str), &e))?;
                let kind = CommitKind::parse(&kind_str)
                    .ok_or_else(|| StoreError::internal(OP, Some(&hash_str), Cause::Corrupt))?;
                let message_str: Option<String> = row
                    .try_get("message")
                    .map_err(|e| db_err(OP, Some(&hash_str), &e))?;
                let message = message_str
                    .map(CommitMessage::parse)
                    .transpose()
                    .map_err(|_| StoreError::internal(OP, Some(&hash_str), Cause::Corrupt))?;
                let created_at: String = row
                    .try_get("created_at")
                    .map_err(|e| db_err(OP, Some(&hash_str), &e))?;
                let created_at_ms = parse_utc_rfc3339_millis(&created_at)
                    .ok_or_else(|| StoreError::internal(OP, Some(&hash_str), Cause::Corrupt))?;

                let item_kind_str: String = row
                    .try_get("item_kind")
                    .map_err(|e| db_err(OP, Some(&hash_str), &e))?;
                let item_kind = kind_from_str(&item_kind_str)
                    .ok_or_else(|| StoreError::internal(OP, Some(&hash_str), Cause::Corrupt))?;
                let target_entry = ItemCommitStats {
                    item_id: target_id.clone(),
                    kind: item_kind,
                    words_added: i64_to_u64(
                        row.try_get("words_added")
                            .map_err(|e| db_err(OP, Some(&hash_str), &e))?,
                    ),
                    words_removed: i64_to_u64(
                        row.try_get("words_removed")
                            .map_err(|e| db_err(OP, Some(&hash_str), &e))?,
                    ),
                    chars_added: i64_to_u64(
                        row.try_get("chars_added")
                            .map_err(|e| db_err(OP, Some(&hash_str), &e))?,
                    ),
                    chars_removed: i64_to_u64(
                        row.try_get("chars_removed")
                            .map_err(|e| db_err(OP, Some(&hash_str), &e))?,
                    ),
                    word_count: i64_to_u64(
                        row.try_get("word_count")
                            .map_err(|e| db_err(OP, Some(&hash_str), &e))?,
                    ),
                    char_count: i64_to_u64(
                        row.try_get("char_count")
                            .map_err(|e| db_err(OP, Some(&hash_str), &e))?,
                    ),
                };

                let scoped_items = match item_kind {
                    ItemKind::Document => vec![target_entry.clone()],
                    ItemKind::Folder => {
                        load_tree_cached_conn(&mut conn, &mut tree_cache, &tree_hash, OP).await?;
                        let parent_tree_hash = match parent_id.as_ref() {
                            Some(pid) => {
                                let pth = load_commit_tree_hash_conn(
                                    &mut conn,
                                    &mut commit_tree_cache,
                                    pid,
                                    OP,
                                )
                                .await?;
                                load_tree_cached_conn(&mut conn, &mut tree_cache, &pth, OP).await?;
                                Some(pth)
                            }
                            None => None,
                        };
                        let (all_c, desc_c) =
                            collect_tree_membership(&tree_hash, target_id, &mut |h| {
                                tree_cache.get(h).cloned().ok_or_else(|| {
                                    StoreError::internal(OP, Some(h.as_str()), Cause::Corrupt)
                                })
                            })?;
                        let desc_p = match parent_tree_hash.as_ref() {
                            Some(pth) => {
                                collect_tree_membership(pth, target_id, &mut |h| {
                                    tree_cache.get(h).cloned().ok_or_else(|| {
                                        StoreError::internal(OP, Some(h.as_str()), Cause::Corrupt)
                                    })
                                })?
                                .1
                            }
                            None => BTreeSet::new(),
                        };

                        let all_commit_items =
                            read_commit_item_stats_conn(&mut conn, &cid, OP).await?;
                        all_commit_items
                            .into_iter()
                            .filter(|entry| {
                                &entry.item_id != target_id
                                    && (desc_c.contains(&entry.item_id)
                                        || (!all_c.contains(&entry.item_id)
                                            && desc_p.contains(&entry.item_id)))
                            })
                            .collect()
                    }
                };

                for entry in &scoped_items {
                    last_commit_for_item.insert(
                        entry.item_id.clone(),
                        (tree_hash.clone(), parent_id.clone()),
                    );
                }
                commits_in_range.push(ProgressCommitInput {
                    commit_id: cid,
                    kind,
                    message,
                    created_at,
                    created_at_ms,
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
        } else {
            let base_row = sqlx::query(
                "SELECT s.total_words, s.total_chars
                 FROM history_commits c
                 JOIN history_commit_stats s ON s.commit_hash = c.hash
                 WHERE c.created_at < ?
                 ORDER BY c.seq DESC
                 LIMIT 1",
            )
            .bind(&from_str)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| db_err(OP, None, &e))?;

            baseline = match base_row {
                None => ProseCounts::default(),
                Some(row) => ProseCounts {
                    words: i64_to_u64(
                        row.try_get("total_words")
                            .map_err(|e| db_err(OP, None, &e))?,
                    ),
                    chars: i64_to_u64(
                        row.try_get("total_chars")
                            .map_err(|e| db_err(OP, None, &e))?,
                    ),
                },
            };

            let rows = sqlx::query(
                "SELECT c.hash, c.seq, c.tree_hash, c.parent_hash, c.kind, c.message, c.created_at,
                        s.words_added, s.words_removed, s.chars_added, s.chars_removed,
                        s.total_words, s.total_chars
                 FROM history_commits c
                 JOIN history_commit_stats s ON s.commit_hash = c.hash
                 WHERE c.created_at >= ? AND c.created_at <= ?
                 ORDER BY c.seq ASC",
            )
            .bind(&from_str)
            .bind(&to_str)
            .fetch_all(&mut *conn)
            .await
            .map_err(|e| db_err(OP, None, &e))?;

            if query.group_by == ProgressGroupBy::Commit && rows.len() > MAX_PROGRESS_COMMITS {
                return Err(StoreError::InvalidProgressQuery(
                    ProgressQueryError::RangeTooLarge,
                ));
            }

            let mut decoded: Vec<StoredCommitRow> = Vec::with_capacity(rows.len());
            for row in rows {
                let rec = decode_commit_row(&row, OP)?;
                commit_tree_cache.insert(rec.id.clone(), rec.tree_hash.clone());
                decoded.push(rec);
            }

            let mut items_by_commit: BTreeMap<CommitId, Vec<ItemCommitStats>> = BTreeMap::new();
            if let (Some(first), Some(last)) = (decoded.first(), decoded.last()) {
                let item_rows = sqlx::query(
                    "SELECT commit_hash, item_id, kind, words_added, words_removed,
                            chars_added, chars_removed, word_count, char_count
                     FROM history_commit_item_stats
                     WHERE seq >= ? AND seq <= ?
                     ORDER BY seq ASC, item_id ASC",
                )
                .bind(first.seq)
                .bind(last.seq)
                .fetch_all(&mut *conn)
                .await
                .map_err(|e| db_err(OP, None, &e))?;

                for row in item_rows {
                    let ch_str: String = row
                        .try_get("commit_hash")
                        .map_err(|e| db_err(OP, None, &e))?;
                    let cid = CommitId::parse(&ch_str)
                        .map_err(|_| StoreError::internal(OP, Some(&ch_str), Cause::Corrupt))?;
                    let entry = decode_item_stats_row(&row, OP)?;
                    items_by_commit.entry(cid).or_default().push(entry);
                }
            }

            for rec in decoded {
                let created_at_ms = parse_utc_rfc3339_millis(&rec.created_at).ok_or_else(|| {
                    StoreError::internal(OP, Some(rec.id.as_str()), Cause::Corrupt)
                })?;
                let scoped_items = items_by_commit.remove(&rec.id).unwrap_or_default();
                for entry in &scoped_items {
                    last_commit_for_item.insert(
                        entry.item_id.clone(),
                        (rec.tree_hash.clone(), rec.parent_id.clone()),
                    );
                }
                commits_in_range.push(ProgressCommitInput {
                    commit_id: rec.id,
                    kind: rec.kind,
                    message: rec.message,
                    created_at: rec.created_at,
                    created_at_ms,
                    delta: rec.delta,
                    scoped_items,
                });
            }
        }

        let mut item_meta: BTreeMap<ItemId, ProgressItemMeta> = BTreeMap::new();
        for (item_id, (tree_hash, parent_id)) in last_commit_for_item {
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
                load_tree_cached_conn(&mut conn, &mut tree_cache, &tree_hash, OP).await?;
                let mut found = find_item_title_in_tree(&tree_hash, &item_id, &mut |h| {
                    tree_cache
                        .get(h)
                        .cloned()
                        .ok_or_else(|| StoreError::internal(OP, Some(h.as_str()), Cause::Corrupt))
                })?;
                if found.is_none()
                    && let Some(ref pid) = parent_id
                {
                    let pth =
                        load_commit_tree_hash_conn(&mut conn, &mut commit_tree_cache, pid, OP)
                            .await?;
                    load_tree_cached_conn(&mut conn, &mut tree_cache, &pth, OP).await?;
                    found = find_item_title_in_tree(&pth, &item_id, &mut |h| {
                        tree_cache.get(h).cloned().ok_or_else(|| {
                            StoreError::internal(OP, Some(h.as_str()), Cause::Corrupt)
                        })
                    })?;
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
            .map_err(StoreError::from)
    }

    pub(crate) async fn restore_commit_impl(
        &self,
        commit_id: CommitId,
        item_id: Option<ItemId>,
    ) -> Result<RestoreOutcome, StoreError> {
        const OP: Operation = Operation::RestoreCommit;
        let mut tx = self
            .begin_write(OP, item_id.as_ref().map(ItemId::as_str))
            .await?;

        let commit_row = read_commit_row(&mut tx, &commit_id, OP).await?;
        let target_flat = load_commit_tree_flat(&mut tx, &commit_row.tree_hash, OP).await?;
        let mut working_tree = load_tree(&mut tx, OP).await?;

        if let Some(target_item_id) = item_id {
            let target_item = target_flat
                .iter()
                .find(|i| i.id == target_item_id)
                .ok_or(StoreError::NotFound)?
                .clone();

            let existing_doc = working_tree
                .find(&target_item_id, ItemKind::Document)
                .is_ok();
            let existing_folder = working_tree.find(&target_item_id, ItemKind::Folder).is_ok();

            match (target_item.kind, existing_doc, existing_folder) {
                (ItemKind::Document, true, false) => {
                    let safety_snapshot_id =
                        pre_restore_safety_snapshot_in_tx(&mut tx, &working_tree, OP).await?;
                    let blob_hash = target_item.blob.ok_or_else(|| {
                        StoreError::internal(OP, Some(target_item_id.as_str()), Cause::Corrupt)
                    })?;
                    let markdown = read_blob_conn(&mut tx, &blob_hash, OP).await?;
                    let rev = blob_hash.revision();
                    let lang = target_item.language.unwrap_or_default();

                    sqlx::query(
                        "UPDATE contents SET markdown = ?, revision = ?, blob_hash = ? WHERE item_id = ?",
                    )
                    .bind(&markdown)
                    .bind(rev.as_str())
                    .bind(blob_hash.as_str())
                    .bind(target_item_id.as_str())
                    .execute(&mut **tx)
                    .await
                    .map_err(|e| db_err(OP, Some(target_item_id.as_str()), &e))?;

                    sqlx::query("UPDATE items SET language = ? WHERE id = ?")
                        .bind(lang.as_str())
                        .bind(target_item_id.as_str())
                        .execute(&mut **tx)
                        .await
                        .map_err(|e| db_err(OP, Some(target_item_id.as_str()), &e))?;

                    tx.commit(OP, Some(target_item_id.as_str())).await?;
                    return Ok(RestoreOutcome {
                        restored_commit_id: commit_id,
                        safety_snapshot_id,
                        restored_item_id: Some(target_item_id),
                    });
                }
                (ItemKind::Folder, _, true)
                | (ItemKind::Document, _, true)
                | (ItemKind::Folder, true, false) => {
                    return Err(StoreError::Conflict(Conflict::RestoreTargetConflict));
                }
                (ItemKind::Document, false, false) => {
                    let dest_parent = target_item
                        .parent_id
                        .as_ref()
                        .filter(|pid| working_tree.find(pid, ItemKind::Folder).is_ok())
                        .cloned();
                    let parent_depth = dest_parent
                        .as_ref()
                        .and_then(|pid| working_tree.lineage(pid).map(|l| l.len()))
                        .unwrap_or(0);
                    if working_tree.len() + 1 > MAX_ITEMS {
                        return Err(StoreError::Invalid(Violation::ItemLimit));
                    }
                    if parent_depth + 1 > MAX_DEPTH {
                        return Err(StoreError::Invalid(Violation::DepthLimit));
                    }

                    let safety_snapshot_id =
                        pre_restore_safety_snapshot_in_tx(&mut tx, &working_tree, OP).await?;
                    let blob_hash = target_item.blob.ok_or_else(|| {
                        StoreError::internal(OP, Some(target_item_id.as_str()), Cause::Corrupt)
                    })?;
                    let markdown = read_blob_conn(&mut tx, &blob_hash, OP).await?;
                    let rev = blob_hash.revision();
                    let lang = target_item.language.unwrap_or_default();

                    let siblings_len = working_tree
                        .children(dest_parent.as_ref())
                        .ok_or(StoreError::NotFound)?
                        .len();
                    let pos = i64::try_from(siblings_len).unwrap_or(i64::MAX);

                    sqlx::query(
                        "INSERT INTO items (id, kind, parent_id, position, title, language)
                         VALUES (?, 'document', ?, ?, ?, ?)",
                    )
                    .bind(target_item.id.as_str())
                    .bind(dest_parent.as_ref().map(ItemId::as_str))
                    .bind(pos)
                    .bind(target_item.title.as_str())
                    .bind(lang.as_str())
                    .execute(&mut **tx)
                    .await
                    .map_err(|e| db_err(OP, Some(target_item_id.as_str()), &e))?;

                    sqlx::query(
                        "INSERT INTO contents (item_id, markdown, revision, blob_hash)
                         VALUES (?, ?, ?, ?)",
                    )
                    .bind(target_item.id.as_str())
                    .bind(&markdown)
                    .bind(rev.as_str())
                    .bind(blob_hash.as_str())
                    .execute(&mut **tx)
                    .await
                    .map_err(|e| db_err(OP, Some(target_item_id.as_str()), &e))?;

                    tx.commit(OP, Some(target_item_id.as_str())).await?;
                    return Ok(RestoreOutcome {
                        restored_commit_id: commit_id,
                        safety_snapshot_id,
                        restored_item_id: Some(target_item_id),
                    });
                }
                (ItemKind::Folder, false, false) => {
                    let mut by_parent: BTreeMap<Option<ItemId>, Vec<&FlattenedCommitItem>> =
                        BTreeMap::new();
                    let mut blobs_by_id: BTreeMap<ItemId, BlobHash> = BTreeMap::new();
                    for item in &target_flat {
                        by_parent
                            .entry(item.parent_id.clone())
                            .or_default()
                            .push(item);
                        if let Some(blob) = &item.blob {
                            blobs_by_id.insert(item.id.clone(), blob.clone());
                        }
                    }

                    let subtree = build_recovery_subtree(&target_item, &by_parent, &working_tree);
                    let recovery_count = subtree.count();
                    let recovery_height = 1 + subtree_height(&subtree.children);

                    let dest_parent = target_item
                        .parent_id
                        .as_ref()
                        .filter(|pid| working_tree.find(pid, ItemKind::Folder).is_ok())
                        .cloned();
                    let parent_depth = dest_parent
                        .as_ref()
                        .and_then(|pid| working_tree.lineage(pid).map(|l| l.len()))
                        .unwrap_or(0);
                    if working_tree.len() + recovery_count > MAX_ITEMS {
                        return Err(StoreError::Invalid(Violation::ItemLimit));
                    }
                    if parent_depth + recovery_height > MAX_DEPTH {
                        return Err(StoreError::Invalid(Violation::DepthLimit));
                    }

                    let safety_snapshot_id =
                        pre_restore_safety_snapshot_in_tx(&mut tx, &working_tree, OP).await?;

                    let siblings_len = working_tree
                        .children(dest_parent.as_ref())
                        .ok_or(StoreError::NotFound)?
                        .len();
                    let pos = i64::try_from(siblings_len).unwrap_or(i64::MAX);
                    insert_recovered_subtree(
                        &mut tx,
                        &subtree,
                        dest_parent.as_ref(),
                        pos,
                        &blobs_by_id,
                        OP,
                    )
                    .await?;

                    let insert_pos = Position {
                        parent_id: dest_parent.clone(),
                        index: siblings_len,
                    };
                    let _ = working_tree.insert(&insert_pos, subtree);
                    if let Some(siblings) = working_tree.children(dest_parent.as_ref()) {
                        renumber_siblings(
                            &mut tx,
                            siblings,
                            dest_parent.as_ref(),
                            OP,
                            Some(target_item_id.as_str()),
                        )
                        .await?;
                    }

                    tx.commit(OP, Some(target_item_id.as_str())).await?;
                    return Ok(RestoreOutcome {
                        restored_commit_id: commit_id,
                        safety_snapshot_id,
                        restored_item_id: Some(target_item_id),
                    });
                }
            }
        }

        // Whole-workspace restore (`item_id` omitted).
        let safety_snapshot_id =
            pre_restore_safety_snapshot_in_tx(&mut tx, &working_tree, OP).await?;

        // Replace `items` and `contents` completely in this single transaction;
        // `agent_*` tables are untouched (ADR 0015).
        sqlx::query("DELETE FROM contents")
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, None, &e))?;
        sqlx::query("DELETE FROM items")
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, None, &e))?;

        let mut next_position: BTreeMap<Option<ItemId>, i64> = BTreeMap::new();
        for item in &target_flat {
            let pos_slot = next_position.entry(item.parent_id.clone()).or_insert(0);
            let pos = *pos_slot;
            *pos_slot += 1;

            let lang_str = item.language.map(Language::as_str);
            sqlx::query(
                "INSERT INTO items (id, kind, parent_id, position, title, language)
                 VALUES (?, ?, ?, ?, ?, ?)",
            )
            .bind(item.id.as_str())
            .bind(kind_to_str(item.kind))
            .bind(item.parent_id.as_ref().map(ItemId::as_str))
            .bind(pos)
            .bind(item.title.as_str())
            .bind(lang_str)
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(item.id.as_str()), &e))?;

            if let Some(blob_hash) = &item.blob {
                let markdown = read_blob_conn(&mut tx, blob_hash, OP).await?;
                let rev = blob_hash.revision();
                sqlx::query(
                    "INSERT INTO contents (item_id, markdown, revision, blob_hash)
                     VALUES (?, ?, ?, ?)",
                )
                .bind(item.id.as_str())
                .bind(&markdown)
                .bind(rev.as_str())
                .bind(blob_hash.as_str())
                .execute(&mut **tx)
                .await
                .map_err(|e| db_err(OP, Some(item.id.as_str()), &e))?;
            }
        }

        tx.commit(OP, Some(commit_id.as_str())).await?;
        Ok(RestoreOutcome {
            restored_commit_id: commit_id,
            safety_snapshot_id,
            restored_item_id: None,
        })
    }

    pub(crate) async fn export_history_impl(&self) -> Result<HistoryDump, StoreError> {
        const OP: Operation = Operation::ExportHistory;
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| db_err(OP, None, &e))?;

        let Some(head) = read_head_conn(&mut conn, OP).await? else {
            return Ok(HistoryDump::default());
        };

        let commit_rows = sqlx::query(
            "SELECT c.hash, c.seq, c.tree_hash, c.parent_hash, c.kind, c.message, c.created_at,
                    s.words_added, s.words_removed, s.chars_added, s.chars_removed,
                    s.total_words, s.total_chars
             FROM history_commits c
             JOIN history_commit_stats s ON s.commit_hash = c.hash
             ORDER BY c.seq ASC",
        )
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| db_err(OP, None, &e))?;

        let mut all_trees_raw: BTreeMap<TreeHash, String> = BTreeMap::new();
        let tree_rows = sqlx::query("SELECT hash, canonical_json FROM history_trees")
            .fetch_all(&mut *conn)
            .await
            .map_err(|e| db_err(OP, None, &e))?;
        for row in tree_rows {
            let h: String = row.try_get("hash").map_err(|e| db_err(OP, None, &e))?;
            let json: String = row
                .try_get("canonical_json")
                .map_err(|e| db_err(OP, Some(&h), &e))?;
            let th = TreeHash::parse(&h)
                .map_err(|_| StoreError::internal(OP, Some(&h), Cause::Corrupt))?;
            all_trees_raw.insert(th, json);
        }

        let mut seen_trees: BTreeSet<TreeHash> = BTreeSet::new();
        let mut seen_blobs: BTreeSet<BlobHash> = BTreeSet::new();
        let mut commits = Vec::with_capacity(commit_rows.len());

        for row in commit_rows {
            let parsed = decode_commit_row(&row, OP)?;
            let stats = read_commit_stats_conn(&mut conn, &parsed.id, OP).await?;
            collect_reachable_objects(
                &parsed.tree_hash,
                &mut |h| {
                    let json = all_trees_raw.get(h).ok_or_else(|| {
                        StoreError::internal(OP, Some(h.as_str()), Cause::Corrupt)
                    })?;
                    parse_canonical_tree_json(json.as_bytes())
                        .ok_or_else(|| StoreError::internal(OP, Some(h.as_str()), Cause::Corrupt))
                },
                &mut seen_trees,
                &mut seen_blobs,
            )?;
            commits.push(HistoryCommitDump {
                id: parsed.id,
                seq: i64_to_u64(parsed.seq),
                tree_hash: parsed.tree_hash,
                parent_id: parsed.parent_id,
                kind: parsed.kind,
                message: parsed.message,
                created_at: parsed.created_at,
                stats,
            });
        }

        let mut trees = Vec::with_capacity(seen_trees.len());
        for hash in seen_trees {
            let canonical_json = all_trees_raw
                .remove(&hash)
                .ok_or_else(|| StoreError::internal(OP, Some(hash.as_str()), Cause::Corrupt))?;
            trees.push(HistoryTreeDump {
                hash,
                canonical_json,
            });
        }

        let mut blobs = Vec::with_capacity(seen_blobs.len());
        for hash in seen_blobs {
            let raw = read_blob_conn(&mut conn, &hash, OP).await?;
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

    pub(crate) async fn import_history_impl(&self, dump: HistoryDump) -> Result<(), StoreError> {
        const OP: Operation = Operation::ImportHistory;
        let mut tx = self.begin_write(OP, None).await?;

        let existing: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM history_commits")
            .fetch_one(&mut **tx)
            .await
            .map_err(|e| db_err(OP, None, &e))?;
        if existing > 0 {
            return Err(StoreError::Conflict(Conflict::NonEmptyDestination));
        }
        let Some(head) = dump.head else {
            tx.commit(OP, None).await?;
            return Ok(());
        };

        for blob in &dump.blobs {
            sqlx::query("INSERT OR IGNORE INTO history_blobs (hash, markdown) VALUES (?, ?)")
                .bind(blob.hash.as_str())
                .bind(blob.markdown.as_str())
                .execute(&mut **tx)
                .await
                .map_err(|e| db_err(OP, Some(blob.hash.as_str()), &e))?;
        }
        for tree in &dump.trees {
            sqlx::query("INSERT OR IGNORE INTO history_trees (hash, canonical_json) VALUES (?, ?)")
                .bind(tree.hash.as_str())
                .bind(&tree.canonical_json)
                .execute(&mut **tx)
                .await
                .map_err(|e| db_err(OP, Some(tree.hash.as_str()), &e))?;
        }
        for commit in &dump.commits {
            let seq = u64_to_i64(commit.seq);
            sqlx::query(
                "INSERT INTO history_commits
                    (hash, seq, tree_hash, parent_hash, kind, message, created_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(commit.id.as_str())
            .bind(seq)
            .bind(commit.tree_hash.as_str())
            .bind(commit.parent_id.as_ref().map(CommitId::as_str))
            .bind(commit.kind.as_str())
            .bind(commit.message.as_ref().map(CommitMessage::as_str))
            .bind(&commit.created_at)
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(commit.id.as_str()), &e))?;

            insert_commit_stats_in_tx(&mut tx, &commit.id, seq, &commit.stats, OP).await?;
        }

        sqlx::query(
            "INSERT INTO history_head (singleton, commit_hash) VALUES (1, ?)
             ON CONFLICT(singleton) DO UPDATE SET commit_hash = excluded.commit_hash",
        )
        .bind(head.as_str())
        .execute(&mut **tx)
        .await
        .map_err(|e| db_err(OP, Some(head.as_str()), &e))?;

        tx.commit(OP, Some(head.as_str())).await?;
        Ok(())
    }
}

async fn read_commit_item_stats_conn(
    conn: &mut SqliteConnection,
    id: &CommitId,
    op: Operation,
) -> Result<Vec<ItemCommitStats>, StoreError> {
    let item_rows = sqlx::query(
        "SELECT item_id, kind, words_added, words_removed, chars_added, chars_removed,
                word_count, char_count
         FROM history_commit_item_stats
         WHERE commit_hash = ?
         ORDER BY item_id ASC",
    )
    .bind(id.as_str())
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| db_err(op, Some(id.as_str()), &e))?;

    let mut items = Vec::with_capacity(item_rows.len());
    for row in item_rows {
        items.push(decode_item_stats_row(&row, op)?);
    }
    Ok(items)
}

fn decode_item_stats_row(
    row: &sqlx::sqlite::SqliteRow,
    op: Operation,
) -> Result<ItemCommitStats, StoreError> {
    let item_str: String = row.try_get("item_id").map_err(|e| db_err(op, None, &e))?;
    let item_id = ItemId::parse(&item_str)
        .map_err(|_| StoreError::internal(op, Some(&item_str), Cause::Corrupt))?;
    let kind_str: String = row
        .try_get("kind")
        .map_err(|e| db_err(op, Some(&item_str), &e))?;
    let kind = kind_from_str(&kind_str)
        .ok_or_else(|| StoreError::internal(op, Some(&item_str), Cause::Corrupt))?;
    Ok(ItemCommitStats {
        item_id,
        kind,
        words_added: i64_to_u64(
            row.try_get("words_added")
                .map_err(|e| db_err(op, Some(&item_str), &e))?,
        ),
        words_removed: i64_to_u64(
            row.try_get("words_removed")
                .map_err(|e| db_err(op, Some(&item_str), &e))?,
        ),
        chars_added: i64_to_u64(
            row.try_get("chars_added")
                .map_err(|e| db_err(op, Some(&item_str), &e))?,
        ),
        chars_removed: i64_to_u64(
            row.try_get("chars_removed")
                .map_err(|e| db_err(op, Some(&item_str), &e))?,
        ),
        word_count: i64_to_u64(
            row.try_get("word_count")
                .map_err(|e| db_err(op, Some(&item_str), &e))?,
        ),
        char_count: i64_to_u64(
            row.try_get("char_count")
                .map_err(|e| db_err(op, Some(&item_str), &e))?,
        ),
    })
}

async fn read_commit_stats_conn(
    conn: &mut SqliteConnection,
    id: &CommitId,
    op: Operation,
) -> Result<CommitStats, StoreError> {
    let header = sqlx::query(
        "SELECT stats_version, words_added, words_removed, chars_added, chars_removed,
                total_words, total_chars
         FROM history_commit_stats
         WHERE commit_hash = ?",
    )
    .bind(id.as_str())
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| db_err(op, Some(id.as_str()), &e))?
    .ok_or(StoreError::NotFound)?;

    let stats_version: i64 = header
        .try_get("stats_version")
        .map_err(|e| db_err(op, Some(id.as_str()), &e))?;
    let delta = CommitDelta {
        words_added: i64_to_u64(
            header
                .try_get("words_added")
                .map_err(|e| db_err(op, Some(id.as_str()), &e))?,
        ),
        words_removed: i64_to_u64(
            header
                .try_get("words_removed")
                .map_err(|e| db_err(op, Some(id.as_str()), &e))?,
        ),
        chars_added: i64_to_u64(
            header
                .try_get("chars_added")
                .map_err(|e| db_err(op, Some(id.as_str()), &e))?,
        ),
        chars_removed: i64_to_u64(
            header
                .try_get("chars_removed")
                .map_err(|e| db_err(op, Some(id.as_str()), &e))?,
        ),
        total_words: i64_to_u64(
            header
                .try_get("total_words")
                .map_err(|e| db_err(op, Some(id.as_str()), &e))?,
        ),
        total_chars: i64_to_u64(
            header
                .try_get("total_chars")
                .map_err(|e| db_err(op, Some(id.as_str()), &e))?,
        ),
    };

    let items = read_commit_item_stats_conn(conn, id, op).await?;

    Ok(CommitStats {
        stats_version: u32::try_from(stats_version).unwrap_or(STATS_VERSION),
        delta,
        items,
    })
}
