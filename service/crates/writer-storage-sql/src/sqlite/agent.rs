//! `AgentStore` implementation on SQLite (ADR 0014).
//!
//! Uses runtime-checked SQLx queries, `BEGIN IMMEDIATE` write transactions,
//! indexed snapshot reference counting for immediate garbage collection, and
//! transactional hooks shared with `WorkspaceStore::place` and `delete`.

use std::collections::{BTreeMap, BTreeSet};

use sqlx::{Row, Sqlite, SqliteConnection, Transaction};
use writer_domain::{
    AbOutcome, AbStats, AbTrialEndedReason, AbTrialMode, AbVariant, AgentSettings, AgentStateDump,
    ArtifactEntryId, ArtifactEntryRef, ArtifactKind, ArtifactOverlays, ArtifactOverride,
    ArtifactSlice, ArtifactSliceEntry, ArtifactSuppression, AuditOutcome, AuditRecord,
    BackgroundAgent, BookArtifactsDump, BookScopeChange, Conflict, CreatedDismissal, CreatedThread,
    Dismissal, DismissalId, DocumentFindings, DocumentFindingsDump, Finding, FindingCategory,
    FindingFallbackPrompts, FindingId, FindingPassage, FindingWithAudit, FindingsUpdate, ItemId,
    Markdown, NewAbOutcome, NewDismissal, NewThread, NewTurn, OpenThreadState, OpenThreadStatus,
    Page, PageQuery, PinnedFinding, ReviewedPassageHash, SnapshotId, SuggestionOutcome,
    SuppressedCitation, TextSnapshot, Thread, ThreadCursor, ThreadDump, ThreadId, ThreadListQuery,
    ThreadSummary, Title, Turn, TurnAddedDocument, TurnAudit, TurnCompletion, TurnCursor, TurnId,
    TurnStatus, TurnWithAudit, count_words, resolve_page_limit,
};
use writer_storage::{
    AgentStore, Cause, Operation, StoreError, StoreFuture, artifact_entry_id_of, quote_sha256_of,
    snapshot_id_of,
};

use crate::serde_dto::{
    StoredAbStats, StoredAgentSettings, StoredArtifactSliceEntry, StoredAuditOutcome,
    StoredAuditRecord, StoredErrorCode, StoredFindingPassage, StoredPinnedFinding,
    StoredSuppressedCitation, StoredTurnAddedDocument, StoredTurnSelection, StoredWhatItRead,
    collect_finding_snapshots, collect_what_it_read_snapshots, error_code_from_str,
    error_code_to_str, initiator_from_str, initiator_to_str, turn_status_from_str,
    turn_status_to_str, update_finding_outcome_stats, update_matchup_stats,
    update_suggestion_outcome_stats, update_variant_stats,
};

use super::{SqliteStore, db_err};

// --- Shared row decoding helpers ---

fn parse_json<T: serde::de::DeserializeOwned>(
    raw: &str,
    op: Operation,
    id: Option<&str>,
) -> Result<T, StoreError> {
    serde_json::from_str(raw).map_err(|_| StoreError::internal(op, id, Cause::Corrupt))
}

fn to_json<T: serde::Serialize>(
    value: &T,
    op: Operation,
    id: Option<&str>,
) -> Result<String, StoreError> {
    serde_json::to_string(value).map_err(|_| StoreError::internal(op, id, Cause::Corrupt))
}

fn decode_thread_row(row: &sqlx::sqlite::SqliteRow, op: Operation) -> Result<Thread, StoreError> {
    let id_str: String = row.try_get("thread_id").map_err(|e| db_err(op, None, &e))?;
    let id = ThreadId::parse(&id_str)
        .map_err(|_| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
    let doc_id_str: String = row
        .try_get("document_id")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let document_id = ItemId::parse(&doc_id_str)
        .map_err(|_| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
    let doc_title_str: String = row
        .try_get("document_title")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let document_title = Title::parse(doc_title_str)
        .map_err(|_| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
    let document_deleted: i64 = row
        .try_get("document_deleted")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let finding_id_str: Option<String> = row
        .try_get("finding_id")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let finding_id = finding_id_str
        .as_deref()
        .map(FindingId::parse)
        .transpose()
        .map_err(|_| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
    let pinned_json: Option<String> = row
        .try_get("pinned_finding_json")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let pinned_finding: Option<PinnedFinding> = match pinned_json {
        Some(raw) => {
            let stored: StoredPinnedFinding = parse_json(&raw, op, Some(&id_str))?;
            Some(
                stored
                    .to_domain()
                    .ok_or_else(|| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?,
            )
        }
        None => None,
    };
    let title_str: String = row
        .try_get("title")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let title = Title::parse(title_str)
        .map_err(|_| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
    let unread: i64 = row
        .try_get("unread")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let streaming: i64 = row
        .try_get("streaming")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let last_snap_str: Option<String> = row
        .try_get("last_turn_snapshot_id")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let last_turn_document_snapshot_id = last_snap_str
        .as_deref()
        .map(SnapshotId::parse)
        .transpose()
        .map_err(|_| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
    let last_draft_str: Option<String> = row
        .try_get("last_turn_draft_snapshot_id")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let last_turn_draft_snapshot_id = last_draft_str
        .as_deref()
        .map(SnapshotId::parse)
        .transpose()
        .map_err(|_| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
    let turn_count: i64 = row
        .try_get("turn_count")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let created_at: String = row
        .try_get("created_at")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let last_activity_at: String = row
        .try_get("last_activity_at")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;

    Ok(Thread {
        id,
        document_id,
        document_title,
        document_deleted: document_deleted != 0,
        finding_id,
        pinned_finding,
        title,
        unread: unread != 0,
        streaming: streaming != 0,
        last_turn_document_snapshot_id,
        last_turn_draft_snapshot_id,
        turn_count: u32::try_from(turn_count).unwrap_or(0),
        created_at,
        last_activity_at,
    })
}

fn decode_turn_row(
    row: &sqlx::sqlite::SqliteRow,
    op: Operation,
) -> Result<TurnWithAudit, StoreError> {
    let id_str: String = row.try_get("turn_id").map_err(|e| db_err(op, None, &e))?;
    let thread_id_str: String = row
        .try_get("thread_id")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let sequence: i64 = row
        .try_get("sequence")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let initiator_str: String = row
        .try_get("initiator")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let user_message: String = row
        .try_get("user_message")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let assistant_reply: String = row
        .try_get("assistant_reply")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let status_str: String = row
        .try_get("status")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let error_code_str: Option<String> = row
        .try_get("error_code")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let draft_snap_str: String = row
        .try_get("draft_snapshot_id")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let continued: i64 = row
        .try_get("continued_against_current_draft")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let selection_json: Option<String> = row
        .try_get("selection_json")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let added_json: String = row
        .try_get("added_documents_json")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let wir_json: String = row
        .try_get("what_it_read_json")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let audit_json: String = row
        .try_get("audit_json")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let created_at: String = row
        .try_get("created_at")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let completed_at: Option<String> = row
        .try_get("completed_at")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let suggestion_outcome_str: Option<String> = row
        .try_get("suggestion_outcome")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;

    let id = TurnId::parse(&id_str)
        .map_err(|_| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
    let thread_id = ThreadId::parse(&thread_id_str)
        .map_err(|_| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
    let initiator = initiator_from_str(&initiator_str)
        .ok_or_else(|| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
    let status = turn_status_from_str(&status_str)
        .ok_or_else(|| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
    let error_code = match error_code_str.as_deref() {
        Some(raw) => Some(
            error_code_from_str(raw)
                .ok_or_else(|| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?,
        ),
        None => None,
    };
    let draft_snapshot_id = SnapshotId::parse(&draft_snap_str)
        .map_err(|_| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
    let selection = match selection_json {
        Some(raw) => {
            let stored: StoredTurnSelection = parse_json(&raw, op, Some(&id_str))?;
            Some(stored.to_domain())
        }
        None => None,
    };
    let stored_added: Vec<StoredTurnAddedDocument> = parse_json(&added_json, op, Some(&id_str))?;
    let mut added_documents: Vec<TurnAddedDocument> = Vec::with_capacity(stored_added.len());
    for doc in stored_added {
        added_documents.push(
            doc.to_domain()
                .ok_or_else(|| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?,
        );
    }
    let stored_wir: StoredWhatItRead = parse_json(&wir_json, op, Some(&id_str))?;
    let what_it_read = stored_wir
        .to_domain()
        .ok_or_else(|| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
    let stored_audit: StoredAuditRecord = parse_json(&audit_json, op, Some(&id_str))?;
    let audit = stored_audit
        .to_domain()
        .ok_or_else(|| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
    let suggestion_outcome = suggestion_outcome_str
        .as_deref()
        .and_then(SuggestionOutcome::parse);

    Ok(TurnWithAudit {
        turn: Turn {
            id,
            thread_id,
            sequence: u32::try_from(sequence).unwrap_or(1),
            initiator,
            user_message,
            assistant_reply,
            status,
            error_code,
            draft_snapshot_id,
            continued_against_current_draft: continued != 0,
            selection,
            added_documents,
            what_it_read,
            created_at,
            completed_at,
        },
        audit,
        suggestion_outcome,
    })
}

fn decode_finding_row(
    row: &sqlx::sqlite::SqliteRow,
    op: Operation,
) -> Result<FindingWithAudit, StoreError> {
    let id_str: String = row
        .try_get("finding_id")
        .map_err(|e| db_err(op, None, &e))?;
    let doc_id_str: String = row
        .try_get("document_id")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let agent_str: String = row
        .try_get("agent")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let cat_str: String = row
        .try_get("category")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let confidence: f64 = row
        .try_get("confidence")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let note: String = row
        .try_get("note")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let passages_json: String = row
        .try_get("passages_json")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let wir_json: String = row
        .try_get("what_it_read_json")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let audit_json: String = row
        .try_get("audit_json")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let created_at: String = row
        .try_get("created_at")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;
    let acted_recorded: i64 = row
        .try_get("acted_recorded")
        .map_err(|e| db_err(op, Some(&id_str), &e))?;

    let id = FindingId::parse(&id_str)
        .map_err(|_| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
    let document_id = ItemId::parse(&doc_id_str)
        .map_err(|_| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
    let agent = BackgroundAgent::parse(&agent_str)
        .ok_or_else(|| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
    let category = FindingCategory::parse(&cat_str)
        .ok_or_else(|| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
    let stored_passages: Vec<StoredFindingPassage> = parse_json(&passages_json, op, Some(&id_str))?;
    let mut passages: Vec<FindingPassage> = Vec::with_capacity(stored_passages.len());
    for p in stored_passages {
        passages.push(
            p.to_domain()
                .ok_or_else(|| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?,
        );
    }
    let stored_wir: StoredWhatItRead = parse_json(&wir_json, op, Some(&id_str))?;
    let what_it_read = stored_wir
        .to_domain()
        .ok_or_else(|| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
    let stored_audit: StoredAuditRecord = parse_json(&audit_json, op, Some(&id_str))?;
    let audit = stored_audit
        .to_domain()
        .ok_or_else(|| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;

    Ok(FindingWithAudit {
        finding: Finding {
            id,
            document_id,
            agent,
            category,
            confidence,
            note,
            passages,
            what_it_read,
            created_at,
        },
        audit,
        acted_recorded: acted_recorded != 0,
    })
}

fn decode_slice_row(
    row: &sqlx::sqlite::SqliteRow,
    op: Operation,
) -> Result<ArtifactSlice, StoreError> {
    let book_str: String = row
        .try_get("book_root_id")
        .map_err(|e| db_err(op, None, &e))?;
    let doc_str: String = row
        .try_get("document_id")
        .map_err(|e| db_err(op, Some(&book_str), &e))?;
    let kind_str: String = row
        .try_get("artifact_kind")
        .map_err(|e| db_err(op, Some(&doc_str), &e))?;
    let content_hash: String = row
        .try_get("content_hash")
        .map_err(|e| db_err(op, Some(&doc_str), &e))?;
    let extracted_at: String = row
        .try_get("extracted_at")
        .map_err(|e| db_err(op, Some(&doc_str), &e))?;
    let wir_json: String = row
        .try_get("what_it_read_json")
        .map_err(|e| db_err(op, Some(&doc_str), &e))?;
    let audit_json: String = row
        .try_get("audit_json")
        .map_err(|e| db_err(op, Some(&doc_str), &e))?;
    let entries_json: String = row
        .try_get("entries_json")
        .map_err(|e| db_err(op, Some(&doc_str), &e))?;

    let book_root_id = ItemId::parse(&book_str)
        .map_err(|_| StoreError::internal(op, Some(&book_str), Cause::Corrupt))?;
    let document_id = ItemId::parse(&doc_str)
        .map_err(|_| StoreError::internal(op, Some(&doc_str), Cause::Corrupt))?;
    let artifact_kind = ArtifactKind::parse(&kind_str)
        .ok_or_else(|| StoreError::internal(op, Some(&doc_str), Cause::Corrupt))?;
    let stored_wir: StoredWhatItRead = parse_json(&wir_json, op, Some(&doc_str))?;
    let what_it_read = stored_wir
        .to_domain()
        .ok_or_else(|| StoreError::internal(op, Some(&doc_str), Cause::Corrupt))?;
    let stored_audit: StoredAuditRecord = parse_json(&audit_json, op, Some(&doc_str))?;
    let audit = stored_audit
        .to_domain()
        .ok_or_else(|| StoreError::internal(op, Some(&doc_str), Cause::Corrupt))?;
    let stored_entries: Vec<StoredArtifactSliceEntry> =
        parse_json(&entries_json, op, Some(&doc_str))?;
    let mut entries: Vec<ArtifactSliceEntry> = Vec::with_capacity(stored_entries.len());
    for entry in stored_entries {
        entries.push(
            entry
                .to_domain()
                .ok_or_else(|| StoreError::internal(op, Some(&doc_str), Cause::Corrupt))?,
        );
    }

    Ok(ArtifactSlice {
        book_root_id,
        document_id,
        artifact_kind,
        content_hash,
        extracted_at,
        what_it_read,
        audit,
        entries,
    })
}

// --- Snapshot ref counting & GC helpers ---

async fn snapshot_exists_tx(
    tx: &mut Transaction<'_, Sqlite>,
    snap_id: &SnapshotId,
    op: Operation,
    op_id: Option<&str>,
) -> Result<bool, StoreError> {
    let found: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM agent_snapshots WHERE snapshot_id = ?")
            .bind(snap_id.as_str())
            .fetch_optional(&mut **tx)
            .await
            .map_err(|e| db_err(op, op_id, &e))?;
    Ok(found.is_some())
}

async fn insert_snapshot_if_missing_tx(
    tx: &mut Transaction<'_, Sqlite>,
    snap_id: &SnapshotId,
    markdown: &Markdown,
    created_at: &str,
    op: Operation,
) -> Result<(), StoreError> {
    let bytes = markdown.as_str().as_bytes();
    let word_count = i64::try_from(count_words(markdown.as_str())).unwrap_or(i64::MAX);
    let byte_length = i64::try_from(bytes.len()).unwrap_or(i64::MAX);
    sqlx::query(
        "INSERT OR IGNORE INTO agent_snapshots (snapshot_id, content, word_count, byte_length, created_at)
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(snap_id.as_str())
    .bind(markdown.as_str())
    .bind(word_count)
    .bind(byte_length)
    .bind(created_at)
    .execute(&mut **tx)
    .await
    .map_err(|e| db_err(op, Some(snap_id.as_str()), &e))?;
    Ok(())
}

fn finding_owner_id_str(doc_id: &str, finding_id: &str) -> String {
    format!("{doc_id}:{finding_id}")
}

fn finding_owner_id(doc_id: &ItemId, finding_id: &FindingId) -> String {
    finding_owner_id_str(doc_id.as_str(), finding_id.as_str())
}

async fn add_snapshot_refs_tx(
    tx: &mut Transaction<'_, Sqlite>,
    owner_kind: &str,
    owner_id: &str,
    snapshot_ids: &BTreeSet<SnapshotId>,
    op: Operation,
) -> Result<(), StoreError> {
    for snap_id in snapshot_ids {
        if snapshot_exists_tx(tx, snap_id, op, Some(owner_id)).await? {
            sqlx::query(
                "INSERT OR IGNORE INTO agent_snapshot_refs (snapshot_id, owner_kind, owner_id)
                 VALUES (?, ?, ?)",
            )
            .bind(snap_id.as_str())
            .bind(owner_kind)
            .bind(owner_id)
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(op, Some(owner_id), &e))?;
        }
    }
    Ok(())
}

/// Releases `(owner_kind, owner_id)` snapshot references (except any explicitly
/// retained pairs) and immediately garbage-collects any previously owned
/// snapshot that now has zero remaining references.
async fn release_snapshot_refs_except_tx(
    tx: &mut Transaction<'_, Sqlite>,
    owners: &[(&str, String)],
    retained: &BTreeMap<(&str, String), BTreeSet<SnapshotId>>,
    op: Operation,
    op_id: Option<&str>,
) -> Result<(), StoreError> {
    if owners.is_empty() {
        return Ok(());
    }
    let mut candidates: BTreeSet<String> = BTreeSet::new();
    for (kind, owner_id) in owners {
        let rows = sqlx::query(
            "SELECT snapshot_id
             FROM agent_snapshot_refs
             WHERE owner_kind = ? AND owner_id = ?",
        )
        .bind(*kind)
        .bind(owner_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(|e| db_err(op, op_id, &e))?;

        let keep = retained.get(&(*kind, owner_id.clone()));
        for row in rows {
            let snap_id: String = row
                .try_get("snapshot_id")
                .map_err(|e| db_err(op, op_id, &e))?;
            let is_retained = keep.is_some_and(|set| {
                SnapshotId::parse(&snap_id).is_ok_and(|parsed| set.contains(&parsed))
            });
            if is_retained {
                continue;
            }
            sqlx::query(
                "DELETE FROM agent_snapshot_refs
                 WHERE snapshot_id = ? AND owner_kind = ? AND owner_id = ?",
            )
            .bind(&snap_id)
            .bind(*kind)
            .bind(owner_id)
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(op, op_id, &e))?;
            candidates.insert(snap_id);
        }
    }

    for snap_id in candidates {
        sqlx::query(
            "DELETE FROM agent_snapshots
             WHERE snapshot_id = ?
               AND NOT EXISTS (
                   SELECT 1 FROM agent_snapshot_refs WHERE snapshot_id = ?
               )",
        )
        .bind(&snap_id)
        .bind(&snap_id)
        .execute(&mut **tx)
        .await
        .map_err(|e| db_err(op, op_id, &e))?;
    }
    Ok(())
}

// --- Settings and A/B stats helpers ---

async fn load_settings_conn(
    conn: &mut SqliteConnection,
    op: Operation,
) -> Result<AgentSettings, StoreError> {
    let raw: Option<String> =
        sqlx::query_scalar("SELECT settings_json FROM agent_settings WHERE singleton = 1")
            .fetch_optional(conn)
            .await
            .map_err(|e| db_err(op, None, &e))?;
    match raw {
        Some(json) => {
            let stored: StoredAgentSettings = parse_json(&json, op, None)?;
            stored
                .to_domain()
                .ok_or_else(|| StoreError::internal(op, None, Cause::Corrupt))
        }
        None => Ok(AgentSettings::default()),
    }
}

async fn save_settings_tx(
    tx: &mut Transaction<'_, Sqlite>,
    settings: &AgentSettings,
    op: Operation,
) -> Result<(), StoreError> {
    let json = to_json(&StoredAgentSettings::from_domain(settings), op, None)?;
    sqlx::query(
        "INSERT INTO agent_settings (singleton, settings_json) VALUES (1, ?)
         ON CONFLICT(singleton) DO UPDATE SET settings_json = excluded.settings_json",
    )
    .bind(&json)
    .execute(&mut **tx)
    .await
    .map_err(|e| db_err(op, None, &e))?;
    Ok(())
}

async fn load_ab_stats_conn(
    conn: &mut SqliteConnection,
    op: Operation,
) -> Result<AbStats, StoreError> {
    let raw: Option<String> =
        sqlx::query_scalar("SELECT stats_json FROM agent_ab_stats WHERE singleton = 1")
            .fetch_optional(conn)
            .await
            .map_err(|e| db_err(op, None, &e))?;
    match raw {
        Some(json) => {
            let stored: StoredAbStats = parse_json(&json, op, None)?;
            stored
                .to_domain()
                .ok_or_else(|| StoreError::internal(op, None, Cause::Corrupt))
        }
        None => Ok(AbStats::default()),
    }
}

async fn save_ab_stats_tx(
    tx: &mut Transaction<'_, Sqlite>,
    stats: &AbStats,
    op: Operation,
) -> Result<(), StoreError> {
    let json = to_json(&StoredAbStats::from_domain(stats), op, None)?;
    sqlx::query(
        "INSERT INTO agent_ab_stats (singleton, stats_json) VALUES (1, ?)
         ON CONFLICT(singleton) DO UPDATE SET stats_json = excluded.stats_json",
    )
    .bind(&json)
    .execute(&mut **tx)
    .await
    .map_err(|e| db_err(op, None, &e))?;
    Ok(())
}

// --- Living-artifact overlay & entry_ref helpers ---

async fn load_overlays_conn(
    conn: &mut SqliteConnection,
    book_root_id: &ItemId,
    op: Operation,
) -> Result<ArtifactOverlays, StoreError> {
    let ov_rows = sqlx::query(
        "SELECT entry_id, artifact_kind, entry_key, title, fields_json, edited_at
         FROM agent_artifact_overrides
         WHERE book_root_id = ?
         ORDER BY artifact_kind ASC, entry_key ASC",
    )
    .bind(book_root_id.as_str())
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;

    let mut overrides = Vec::with_capacity(ov_rows.len());
    for row in ov_rows {
        let entry_id_str: String = row
            .try_get("entry_id")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
        let kind_str: String = row
            .try_get("artifact_kind")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
        let entry_key: String = row
            .try_get("entry_key")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
        let title: String = row
            .try_get("title")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
        let fields_json: String = row
            .try_get("fields_json")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
        let edited_at: String = row
            .try_get("edited_at")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;

        overrides.push(ArtifactOverride {
            entry_id: ArtifactEntryId::parse(&entry_id_str)
                .map_err(|_| StoreError::internal(op, Some(&entry_id_str), Cause::Corrupt))?,
            book_root_id: book_root_id.clone(),
            artifact_kind: ArtifactKind::parse(&kind_str)
                .ok_or_else(|| StoreError::internal(op, Some(&entry_id_str), Cause::Corrupt))?,
            entry_key,
            title,
            fields: parse_json(&fields_json, op, Some(&entry_id_str))?,
            edited_at,
        });
    }

    let sup_rows = sqlx::query(
        "SELECT entry_id, artifact_kind, entry_key, suppressed_citations_json, deleted_at
         FROM agent_artifact_suppressions
         WHERE book_root_id = ?
         ORDER BY artifact_kind ASC, entry_key ASC",
    )
    .bind(book_root_id.as_str())
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;

    let mut suppressions = Vec::with_capacity(sup_rows.len());
    for row in sup_rows {
        let entry_id_str: String = row
            .try_get("entry_id")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
        let kind_str: String = row
            .try_get("artifact_kind")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
        let entry_key: String = row
            .try_get("entry_key")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
        let cites_json: String = row
            .try_get("suppressed_citations_json")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
        let deleted_at: String = row
            .try_get("deleted_at")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;

        let stored_cites: Vec<StoredSuppressedCitation> =
            parse_json(&cites_json, op, Some(&entry_id_str))?;
        let mut suppressed_citations = Vec::with_capacity(stored_cites.len());
        for c in stored_cites {
            suppressed_citations
                .push(c.to_domain().ok_or_else(|| {
                    StoreError::internal(op, Some(&entry_id_str), Cause::Corrupt)
                })?);
        }
        suppressions.push(ArtifactSuppression {
            entry_id: ArtifactEntryId::parse(&entry_id_str)
                .map_err(|_| StoreError::internal(op, Some(&entry_id_str), Cause::Corrupt))?,
            book_root_id: book_root_id.clone(),
            artifact_kind: ArtifactKind::parse(&kind_str)
                .ok_or_else(|| StoreError::internal(op, Some(&entry_id_str), Cause::Corrupt))?,
            entry_key,
            suppressed_citations,
            deleted_at,
        });
    }

    let state_rows = sqlx::query(
        "SELECT entry_id, entry_key, status, updated_at
         FROM agent_open_thread_states
         WHERE book_root_id = ?
         ORDER BY entry_key ASC",
    )
    .bind(book_root_id.as_str())
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;

    let mut open_thread_states = Vec::with_capacity(state_rows.len());
    for row in state_rows {
        let entry_id_str: String = row
            .try_get("entry_id")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
        let entry_key: String = row
            .try_get("entry_key")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
        let status_str: String = row
            .try_get("status")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
        let updated_at: String = row
            .try_get("updated_at")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;

        open_thread_states.push(OpenThreadState {
            entry_id: ArtifactEntryId::parse(&entry_id_str)
                .map_err(|_| StoreError::internal(op, Some(&entry_id_str), Cause::Corrupt))?,
            book_root_id: book_root_id.clone(),
            entry_key,
            status: OpenThreadStatus::parse(&status_str)
                .ok_or_else(|| StoreError::internal(op, Some(&entry_id_str), Cause::Corrupt))?,
            updated_at,
        });
    }

    Ok(ArtifactOverlays {
        overrides,
        suppressions,
        open_thread_states,
    })
}

async fn rebuild_book_entry_refs_tx(
    tx: &mut Transaction<'_, Sqlite>,
    book_root_id: &ItemId,
    op: Operation,
) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM agent_artifact_entry_refs WHERE book_root_id = ?")
        .bind(book_root_id.as_str())
        .execute(&mut **tx)
        .await
        .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;

    let slice_rows = sqlx::query(
        "SELECT artifact_kind, entries_json
         FROM agent_artifact_slices
         WHERE book_root_id = ?",
    )
    .bind(book_root_id.as_str())
    .fetch_all(&mut **tx)
    .await
    .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;

    let mut refs: BTreeMap<String, (String, String)> = BTreeMap::new();
    for row in slice_rows {
        let kind_str: String = row
            .try_get("artifact_kind")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
        let entries_json: String = row
            .try_get("entries_json")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
        let entries: Vec<StoredArtifactSliceEntry> =
            parse_json(&entries_json, op, Some(book_root_id.as_str()))?;
        for entry in entries {
            refs.insert(entry.entry_id, (kind_str.clone(), entry.entry_key));
        }
    }

    for row in sqlx::query(
        "SELECT entry_id, artifact_kind, entry_key
         FROM agent_artifact_overrides
         WHERE book_root_id = ?",
    )
    .bind(book_root_id.as_str())
    .fetch_all(&mut **tx)
    .await
    .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?
    {
        let eid: String = row
            .try_get("entry_id")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
        let kind: String = row
            .try_get("artifact_kind")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
        let key: String = row
            .try_get("entry_key")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
        refs.insert(eid, (kind, key));
    }

    for row in sqlx::query(
        "SELECT entry_id, artifact_kind, entry_key
         FROM agent_artifact_suppressions
         WHERE book_root_id = ?",
    )
    .bind(book_root_id.as_str())
    .fetch_all(&mut **tx)
    .await
    .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?
    {
        let eid: String = row
            .try_get("entry_id")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
        let kind: String = row
            .try_get("artifact_kind")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
        let key: String = row
            .try_get("entry_key")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
        refs.insert(eid, (kind, key));
    }

    for row in sqlx::query(
        "SELECT entry_id, entry_key
         FROM agent_open_thread_states
         WHERE book_root_id = ?",
    )
    .bind(book_root_id.as_str())
    .fetch_all(&mut **tx)
    .await
    .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?
    {
        let eid: String = row
            .try_get("entry_id")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
        let key: String = row
            .try_get("entry_key")
            .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
        refs.insert(eid, (ArtifactKind::OpenThreads.as_str().to_owned(), key));
    }

    for (entry_id, (kind, entry_key)) in refs {
        sqlx::query(
            "INSERT OR REPLACE INTO agent_artifact_entry_refs
             (entry_id, book_root_id, artifact_kind, entry_key)
             VALUES (?, ?, ?, ?)",
        )
        .bind(&entry_id)
        .bind(book_root_id.as_str())
        .bind(&kind)
        .bind(&entry_key)
        .execute(&mut **tx)
        .await
        .map_err(|e| db_err(op, Some(&entry_id), &e))?;
    }
    Ok(())
}

async fn upsert_slice_tx(
    tx: &mut Transaction<'_, Sqlite>,
    slice: &ArtifactSlice,
    op: Operation,
) -> Result<(), StoreError> {
    let wir_json = to_json(
        &StoredWhatItRead::from_domain(&slice.what_it_read),
        op,
        Some(slice.document_id.as_str()),
    )?;
    let audit_json = to_json(
        &StoredAuditRecord::from_domain(&slice.audit),
        op,
        Some(slice.document_id.as_str()),
    )?;
    let stored_entries: Vec<StoredArtifactSliceEntry> = slice
        .entries
        .iter()
        .map(StoredArtifactSliceEntry::from_domain)
        .collect();
    let entries_json = to_json(&stored_entries, op, Some(slice.document_id.as_str()))?;

    sqlx::query(
        "INSERT INTO agent_artifact_slices
         (book_root_id, document_id, artifact_kind, content_hash, extracted_at, what_it_read_json, audit_json, entries_json)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(book_root_id, document_id, artifact_kind) DO UPDATE SET
             content_hash = excluded.content_hash,
             extracted_at = excluded.extracted_at,
             what_it_read_json = excluded.what_it_read_json,
             audit_json = excluded.audit_json,
             entries_json = excluded.entries_json",
    )
    .bind(slice.book_root_id.as_str())
    .bind(slice.document_id.as_str())
    .bind(slice.artifact_kind.as_str())
    .bind(&slice.content_hash)
    .bind(&slice.extracted_at)
    .bind(&wir_json)
    .bind(&audit_json)
    .bind(&entries_json)
    .execute(&mut **tx)
    .await
    .map_err(|e| db_err(op, Some(slice.document_id.as_str()), &e))?;
    Ok(())
}

async fn replace_book_overlays_tx(
    tx: &mut Transaction<'_, Sqlite>,
    book_root_id: &ItemId,
    overlays: &ArtifactOverlays,
    op: Operation,
) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM agent_artifact_overrides WHERE book_root_id = ?")
        .bind(book_root_id.as_str())
        .execute(&mut **tx)
        .await
        .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
    sqlx::query("DELETE FROM agent_artifact_suppressions WHERE book_root_id = ?")
        .bind(book_root_id.as_str())
        .execute(&mut **tx)
        .await
        .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;
    sqlx::query("DELETE FROM agent_open_thread_states WHERE book_root_id = ?")
        .bind(book_root_id.as_str())
        .execute(&mut **tx)
        .await
        .map_err(|e| db_err(op, Some(book_root_id.as_str()), &e))?;

    for ov in &overlays.overrides {
        let fields_json = to_json(&ov.fields, op, Some(ov.entry_id.as_str()))?;
        sqlx::query(
            "INSERT INTO agent_artifact_overrides
             (book_root_id, artifact_kind, entry_key, entry_id, title, fields_json, edited_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(book_root_id.as_str())
        .bind(ov.artifact_kind.as_str())
        .bind(&ov.entry_key)
        .bind(ov.entry_id.as_str())
        .bind(&ov.title)
        .bind(&fields_json)
        .bind(&ov.edited_at)
        .execute(&mut **tx)
        .await
        .map_err(|e| db_err(op, Some(ov.entry_id.as_str()), &e))?;
    }

    for sup in &overlays.suppressions {
        let stored_cites: Vec<StoredSuppressedCitation> = sup
            .suppressed_citations
            .iter()
            .map(StoredSuppressedCitation::from_domain)
            .collect();
        let cites_json = to_json(&stored_cites, op, Some(sup.entry_id.as_str()))?;
        sqlx::query(
            "INSERT INTO agent_artifact_suppressions
             (book_root_id, artifact_kind, entry_key, entry_id, suppressed_citations_json, deleted_at)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(book_root_id.as_str())
        .bind(sup.artifact_kind.as_str())
        .bind(&sup.entry_key)
        .bind(sup.entry_id.as_str())
        .bind(&cites_json)
        .bind(&sup.deleted_at)
        .execute(&mut **tx)
        .await
        .map_err(|e| db_err(op, Some(sup.entry_id.as_str()), &e))?;
    }

    for st in &overlays.open_thread_states {
        sqlx::query(
            "INSERT INTO agent_open_thread_states
             (book_root_id, entry_key, entry_id, status, updated_at)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(book_root_id.as_str())
        .bind(&st.entry_key)
        .bind(st.entry_id.as_str())
        .bind(st.status.as_str())
        .bind(&st.updated_at)
        .execute(&mut **tx)
        .await
        .map_err(|e| db_err(op, Some(st.entry_id.as_str()), &e))?;
    }
    Ok(())
}

// --- Transactional workspace lifecycle hooks (shared with workspace.rs) ---

pub(crate) async fn on_documents_deleted_tx(
    tx: &mut Transaction<'_, Sqlite>,
    document_ids: &[ItemId],
    deleted_book_roots: &[ItemId],
) -> Result<(), StoreError> {
    const OP: Operation = Operation::OnDocumentsDeleted;
    if document_ids.is_empty() && deleted_book_roots.is_empty() {
        return Ok(());
    }

    let mut removed_finding_owners: Vec<(&str, String)> = Vec::new();
    for doc_id in document_ids {
        sqlx::query("UPDATE agent_threads SET document_deleted = 1 WHERE document_id = ?")
            .bind(doc_id.as_str())
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?;

        let f_rows = sqlx::query("SELECT finding_id FROM agent_findings WHERE document_id = ?")
            .bind(doc_id.as_str())
            .fetch_all(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?;
        for row in f_rows {
            let fid: String = row
                .try_get("finding_id")
                .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?;
            removed_finding_owners.push(("finding", finding_owner_id_str(doc_id.as_str(), &fid)));
        }

        sqlx::query("DELETE FROM agent_findings WHERE document_id = ?")
            .bind(doc_id.as_str())
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?;
        sqlx::query("DELETE FROM agent_dismissals WHERE document_id = ?")
            .bind(doc_id.as_str())
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?;
        sqlx::query("DELETE FROM agent_reviewed_hashes WHERE document_id = ?")
            .bind(doc_id.as_str())
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?;
    }

    release_snapshot_refs_except_tx(tx, &removed_finding_owners, &BTreeMap::new(), OP, None)
        .await?;

    let deleted_roots_set: BTreeSet<&ItemId> = deleted_book_roots.iter().collect();
    for root_id in deleted_book_roots {
        sqlx::query("DELETE FROM agent_artifact_slices WHERE book_root_id = ?")
            .bind(root_id.as_str())
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(root_id.as_str()), &e))?;
        sqlx::query("DELETE FROM agent_artifact_overrides WHERE book_root_id = ?")
            .bind(root_id.as_str())
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(root_id.as_str()), &e))?;
        sqlx::query("DELETE FROM agent_artifact_suppressions WHERE book_root_id = ?")
            .bind(root_id.as_str())
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(root_id.as_str()), &e))?;
        sqlx::query("DELETE FROM agent_open_thread_states WHERE book_root_id = ?")
            .bind(root_id.as_str())
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(root_id.as_str()), &e))?;
        sqlx::query("DELETE FROM agent_artifact_entry_refs WHERE book_root_id = ?")
            .bind(root_id.as_str())
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(root_id.as_str()), &e))?;
    }

    if !document_ids.is_empty() {
        let mut touched_books: BTreeSet<ItemId> = BTreeSet::new();
        for doc_id in document_ids {
            let rows = sqlx::query(
                "SELECT DISTINCT book_root_id FROM agent_artifact_slices WHERE document_id = ?",
            )
            .bind(doc_id.as_str())
            .fetch_all(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?;
            for row in rows {
                let root_str: String = row
                    .try_get("book_root_id")
                    .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?;
                if let Ok(root_id) = ItemId::parse(&root_str)
                    && !deleted_roots_set.contains(&root_id)
                {
                    touched_books.insert(root_id);
                }
            }
            sqlx::query("DELETE FROM agent_artifact_slices WHERE document_id = ?")
                .bind(doc_id.as_str())
                .execute(&mut **tx)
                .await
                .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?;
        }
        for book_root_id in touched_books {
            rebuild_book_entry_refs_tx(tx, &book_root_id, OP).await?;
        }
    }

    Ok(())
}

pub(crate) async fn on_items_moved_tx(
    tx: &mut Transaction<'_, Sqlite>,
    moves: &[BookScopeChange],
    retired_book_roots: &[ItemId],
) -> Result<(), StoreError> {
    const OP: Operation = Operation::OnItemsMoved;
    if moves.is_empty() && retired_book_roots.is_empty() {
        return Ok(());
    }

    let mut moves_by_old: BTreeMap<ItemId, Vec<&BookScopeChange>> = BTreeMap::new();
    let mut affected_roots: BTreeSet<ItemId> = BTreeSet::new();
    for mv in moves {
        if mv.old_book_root_id == mv.new_book_root_id {
            continue;
        }
        moves_by_old
            .entry(mv.old_book_root_id.clone())
            .or_default()
            .push(mv);
        affected_roots.insert(mv.old_book_root_id.clone());
        affected_roots.insert(mv.new_book_root_id.clone());
    }
    let retired_set: BTreeSet<ItemId> = retired_book_roots.iter().cloned().collect();
    for root in &retired_set {
        affected_roots.insert(root.clone());
    }

    let mut moved_key_dests: BTreeMap<(ItemId, ArtifactKind, String), BTreeSet<ItemId>> =
        BTreeMap::new();
    let mut doc_dest_by_old: BTreeMap<(ItemId, ItemId), ItemId> = BTreeMap::new();

    // 1. Move each moved document's slices and recompute opaque entry_ids under new_book_root_id.
    for (old_root, group) in &moves_by_old {
        for mv in group {
            doc_dest_by_old.insert(
                (old_root.clone(), mv.document_id.clone()),
                mv.new_book_root_id.clone(),
            );
            let rows = sqlx::query(
                "SELECT book_root_id, document_id, artifact_kind, content_hash, extracted_at,
                        what_it_read_json, audit_json, entries_json
                 FROM agent_artifact_slices
                 WHERE book_root_id = ? AND document_id = ?",
            )
            .bind(old_root.as_str())
            .bind(mv.document_id.as_str())
            .fetch_all(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(mv.document_id.as_str()), &e))?;

            if rows.is_empty() {
                continue;
            }
            for row in rows {
                let mut slice = decode_slice_row(&row, OP)?;
                slice.book_root_id = mv.new_book_root_id.clone();
                for entry in &mut slice.entries {
                    entry.entry_id = artifact_entry_id_of(
                        &mv.new_book_root_id,
                        slice.artifact_kind,
                        &entry.entry_key,
                    );
                    moved_key_dests
                        .entry((
                            old_root.clone(),
                            slice.artifact_kind,
                            entry.entry_key.clone(),
                        ))
                        .or_default()
                        .insert(mv.new_book_root_id.clone());
                }
                upsert_slice_tx(tx, &slice, OP).await?;
            }
            sqlx::query(
                "DELETE FROM agent_artifact_slices WHERE book_root_id = ? AND document_id = ?",
            )
            .bind(old_root.as_str())
            .bind(mv.document_id.as_str())
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(mv.document_id.as_str()), &e))?;
        }
    }

    // 2. Migrate overlays for every affected source book root (retired or surviving).
    let source_roots: BTreeSet<ItemId> = moves_by_old
        .keys()
        .cloned()
        .chain(retired_set.iter().cloned())
        .collect();

    for old_root in source_roots {
        let old_overlays = load_overlays_conn(&mut *tx, &old_root, OP).await?;
        if old_overlays.overrides.is_empty()
            && old_overlays.suppressions.is_empty()
            && old_overlays.open_thread_states.is_empty()
        {
            continue;
        }

        let is_retired = retired_set.contains(&old_root);
        let unique_retired_dest = if is_retired {
            let dests: BTreeSet<ItemId> = moves_by_old
                .get(&old_root)
                .into_iter()
                .flatten()
                .map(|m| m.new_book_root_id.clone())
                .collect();
            if dests.len() == 1 {
                dests.into_iter().next()
            } else {
                None
            }
        } else {
            None
        };

        let remaining_keys: BTreeSet<(ArtifactKind, String)> = if is_retired {
            BTreeSet::new()
        } else {
            let rem_rows = sqlx::query(
                "SELECT book_root_id, document_id, artifact_kind, content_hash, extracted_at,
                        what_it_read_json, audit_json, entries_json
                 FROM agent_artifact_slices
                 WHERE book_root_id = ?",
            )
            .bind(old_root.as_str())
            .fetch_all(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(old_root.as_str()), &e))?;
            let mut set = BTreeSet::new();
            for row in rem_rows {
                let slice = decode_slice_row(&row, OP)?;
                for entry in slice.entries {
                    set.insert((slice.artifact_kind, entry.entry_key));
                }
            }
            set
        };

        let mut keep_overrides = Vec::new();
        let mut migrate_overrides: BTreeMap<ItemId, Vec<ArtifactOverride>> = BTreeMap::new();
        for ov in old_overlays.overrides {
            let target = if is_retired {
                unique_retired_dest.clone().or_else(|| {
                    moved_key_dests
                        .get(&(old_root.clone(), ov.artifact_kind, ov.entry_key.clone()))
                        .filter(|s| s.len() == 1)
                        .and_then(|s| s.iter().next().cloned())
                })
            } else if !remaining_keys.contains(&(ov.artifact_kind, ov.entry_key.clone())) {
                moved_key_dests
                    .get(&(old_root.clone(), ov.artifact_kind, ov.entry_key.clone()))
                    .filter(|s| s.len() == 1)
                    .and_then(|s| s.iter().next().cloned())
            } else {
                None
            };
            if let Some(dest) = target {
                migrate_overrides.entry(dest).or_default().push(ov);
            } else if !is_retired {
                keep_overrides.push(ov);
            }
        }

        let mut keep_states = Vec::new();
        let mut migrate_states: BTreeMap<ItemId, Vec<OpenThreadState>> = BTreeMap::new();
        for st in old_overlays.open_thread_states {
            let target = if is_retired {
                unique_retired_dest.clone().or_else(|| {
                    moved_key_dests
                        .get(&(
                            old_root.clone(),
                            ArtifactKind::OpenThreads,
                            st.entry_key.clone(),
                        ))
                        .filter(|s| s.len() == 1)
                        .and_then(|s| s.iter().next().cloned())
                })
            } else if !remaining_keys.contains(&(ArtifactKind::OpenThreads, st.entry_key.clone())) {
                moved_key_dests
                    .get(&(
                        old_root.clone(),
                        ArtifactKind::OpenThreads,
                        st.entry_key.clone(),
                    ))
                    .filter(|s| s.len() == 1)
                    .and_then(|s| s.iter().next().cloned())
            } else {
                None
            };
            if let Some(dest) = target {
                migrate_states.entry(dest).or_default().push(st);
            } else if !is_retired {
                keep_states.push(st);
            }
        }

        let mut keep_suppressions = Vec::new();
        let mut migrate_suppressions: BTreeMap<ItemId, Vec<ArtifactSuppression>> = BTreeMap::new();
        for sup in old_overlays.suppressions {
            if is_retired {
                if let Some(ref dest) = unique_retired_dest {
                    migrate_suppressions
                        .entry(dest.clone())
                        .or_default()
                        .push(sup);
                } else {
                    let mut by_dest: BTreeMap<ItemId, Vec<SuppressedCitation>> = BTreeMap::new();
                    for cite in sup.suppressed_citations {
                        if let Some(dest) =
                            doc_dest_by_old.get(&(old_root.clone(), cite.document_id.clone()))
                        {
                            by_dest.entry(dest.clone()).or_default().push(cite);
                        }
                    }
                    for (dest, cites) in by_dest {
                        migrate_suppressions.entry(dest.clone()).or_default().push(
                            ArtifactSuppression {
                                entry_id: artifact_entry_id_of(
                                    &dest,
                                    sup.artifact_kind,
                                    &sup.entry_key,
                                ),
                                book_root_id: dest,
                                artifact_kind: sup.artifact_kind,
                                entry_key: sup.entry_key.clone(),
                                suppressed_citations: cites,
                                deleted_at: sup.deleted_at.clone(),
                            },
                        );
                    }
                }
            } else {
                let mut stay_cites = Vec::new();
                let mut by_dest: BTreeMap<ItemId, Vec<SuppressedCitation>> = BTreeMap::new();
                for cite in &sup.suppressed_citations {
                    if let Some(dest) =
                        doc_dest_by_old.get(&(old_root.clone(), cite.document_id.clone()))
                    {
                        by_dest.entry(dest.clone()).or_default().push(cite.clone());
                    } else {
                        stay_cites.push(cite.clone());
                    }
                }
                if !stay_cites.is_empty() {
                    keep_suppressions.push(ArtifactSuppression {
                        suppressed_citations: stay_cites,
                        ..sup.clone()
                    });
                }
                for (dest, cites) in by_dest {
                    migrate_suppressions.entry(dest.clone()).or_default().push(
                        ArtifactSuppression {
                            entry_id: artifact_entry_id_of(
                                &dest,
                                sup.artifact_kind,
                                &sup.entry_key,
                            ),
                            book_root_id: dest,
                            artifact_kind: sup.artifact_kind,
                            entry_key: sup.entry_key.clone(),
                            suppressed_citations: cites,
                            deleted_at: sup.deleted_at.clone(),
                        },
                    );
                }
            }
        }

        // Write remaining overlays back to old_root first so UNIQUE(entry_id) cannot collide
        // if anything is rewritten, then merge migrated overlays into each destination root.
        replace_book_overlays_tx(
            tx,
            &old_root,
            &ArtifactOverlays {
                overrides: keep_overrides,
                suppressions: keep_suppressions,
                open_thread_states: keep_states,
            },
            OP,
        )
        .await?;

        let dest_roots: BTreeSet<ItemId> = migrate_overrides
            .keys()
            .chain(migrate_states.keys())
            .chain(migrate_suppressions.keys())
            .cloned()
            .collect();

        for dest_root in dest_roots {
            let mut dest_overlays = load_overlays_conn(&mut *tx, &dest_root, OP).await?;
            if let Some(ovs) = migrate_overrides.remove(&dest_root) {
                for mut ov in ovs {
                    let exists = dest_overlays.overrides.iter().any(|existing| {
                        existing.artifact_kind == ov.artifact_kind
                            && existing.entry_key == ov.entry_key
                    });
                    if !exists {
                        ov.book_root_id = dest_root.clone();
                        ov.entry_id =
                            artifact_entry_id_of(&dest_root, ov.artifact_kind, &ov.entry_key);
                        dest_overlays.overrides.push(ov);
                    }
                }
            }
            if let Some(sups) = migrate_suppressions.remove(&dest_root) {
                for mut sup in sups {
                    sup.book_root_id = dest_root.clone();
                    sup.entry_id =
                        artifact_entry_id_of(&dest_root, sup.artifact_kind, &sup.entry_key);
                    if let Some(existing) = dest_overlays.suppressions.iter_mut().find(|s| {
                        s.artifact_kind == sup.artifact_kind && s.entry_key == sup.entry_key
                    }) {
                        let mut union: BTreeSet<SuppressedCitation> =
                            existing.suppressed_citations.iter().cloned().collect();
                        for c in sup.suppressed_citations {
                            union.insert(c);
                        }
                        existing.suppressed_citations = union.into_iter().collect();
                    } else {
                        dest_overlays.suppressions.push(sup);
                    }
                }
            }
            if let Some(states) = migrate_states.remove(&dest_root) {
                for mut st in states {
                    st.book_root_id = dest_root.clone();
                    st.entry_id =
                        artifact_entry_id_of(&dest_root, ArtifactKind::OpenThreads, &st.entry_key);
                    if let Some(existing) = dest_overlays
                        .open_thread_states
                        .iter_mut()
                        .find(|s| s.entry_key == st.entry_key)
                    {
                        if st.status == OpenThreadStatus::IntentionallyOpen {
                            existing.status = OpenThreadStatus::IntentionallyOpen;
                        }
                    } else {
                        dest_overlays.open_thread_states.push(st);
                    }
                }
            }
            replace_book_overlays_tx(tx, &dest_root, &dest_overlays, OP).await?;
        }
    }

    for root in &affected_roots {
        rebuild_book_entry_refs_tx(tx, root, OP).await?;
    }
    Ok(())
}

// --- AgentStore implementation ---

impl AgentStore for SqliteStore {
    fn put_snapshot(&self, content: Markdown) -> StoreFuture<'_, TextSnapshot> {
        Box::pin(async move {
            const OP: Operation = Operation::PutSnapshot;
            let bytes = content.as_str().as_bytes();
            let id = snapshot_id_of(bytes);
            let word_count = u32::try_from(count_words(content.as_str())).unwrap_or(u32::MAX);
            let byte_length = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
            let ts = self.next_timestamp();

            let mut tx = self.begin_write(OP, Some(id.as_str())).await?;
            insert_snapshot_if_missing_tx(&mut tx, &id, &content, &ts, OP).await?;
            let created_at: String =
                sqlx::query_scalar("SELECT created_at FROM agent_snapshots WHERE snapshot_id = ?")
                    .bind(id.as_str())
                    .fetch_one(&mut **tx)
                    .await
                    .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
            tx.commit(OP, Some(id.as_str())).await?;

            Ok(TextSnapshot {
                snapshot_id: id,
                content,
                word_count,
                byte_length,
                created_at,
            })
        })
    }

    fn get_snapshot(&self, id: &SnapshotId) -> StoreFuture<'_, TextSnapshot> {
        let id = id.clone();
        Box::pin(async move {
            const OP: Operation = Operation::GetSnapshot;
            let row = sqlx::query(
                "SELECT content, word_count, byte_length, created_at
                 FROM agent_snapshots
                 WHERE snapshot_id = ?",
            )
            .bind(id.as_str())
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| db_err(OP, Some(id.as_str()), &e))?
            .ok_or(StoreError::NotFound)?;

            let raw_content: String = row
                .try_get("content")
                .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
            let word_count: i64 = row
                .try_get("word_count")
                .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
            let byte_length: i64 = row
                .try_get("byte_length")
                .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
            let created_at: String = row
                .try_get("created_at")
                .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;

            let markdown = Markdown::parse(raw_content)
                .map_err(|_| StoreError::internal(OP, Some(id.as_str()), Cause::Corrupt))?;
            Ok(TextSnapshot {
                snapshot_id: id,
                content: markdown,
                word_count: u32::try_from(word_count).unwrap_or(u32::MAX),
                byte_length: u32::try_from(byte_length).unwrap_or(u32::MAX),
                created_at,
            })
        })
    }

    fn list_threads(&self, query: ThreadListQuery) -> StoreFuture<'_, Page<ThreadSummary>> {
        Box::pin(async move {
            const OP: Operation = Operation::ListThreads;
            let limit = resolve_page_limit(query.limit)?;
            let cursor = match query.cursor.as_deref() {
                Some(raw) => Some(ThreadCursor::decode(raw, query.document_id.as_ref())?),
                None => None,
            };
            let fetch_limit = i64::try_from(limit + 1).unwrap_or(i64::MAX);

            let rows = match (&query.document_id, &cursor) {
                (None, None) => {
                    sqlx::query(
                        "SELECT thread_id, document_id, document_title, document_deleted,
                                finding_id, pinned_finding_json, title, unread, streaming,
                                last_turn_snapshot_id, last_turn_draft_snapshot_id,
                                turn_count, created_at, last_activity_at
                         FROM agent_threads
                         ORDER BY last_activity_at DESC, thread_id DESC
                         LIMIT ?",
                    )
                    .bind(fetch_limit)
                    .fetch_all(&self.pool)
                    .await
                }
                (Some(doc_id), None) => {
                    sqlx::query(
                        "SELECT thread_id, document_id, document_title, document_deleted,
                                finding_id, pinned_finding_json, title, unread, streaming,
                                last_turn_snapshot_id, last_turn_draft_snapshot_id,
                                turn_count, created_at, last_activity_at
                         FROM agent_threads
                         WHERE document_id = ?
                         ORDER BY last_activity_at DESC, thread_id DESC
                         LIMIT ?",
                    )
                    .bind(doc_id.as_str())
                    .bind(fetch_limit)
                    .fetch_all(&self.pool)
                    .await
                }
                (None, Some(cur)) => {
                    sqlx::query(
                        "SELECT thread_id, document_id, document_title, document_deleted,
                                finding_id, pinned_finding_json, title, unread, streaming,
                                last_turn_snapshot_id, last_turn_draft_snapshot_id,
                                turn_count, created_at, last_activity_at
                         FROM agent_threads
                         WHERE last_activity_at < ?
                            OR (last_activity_at = ? AND thread_id < ?)
                         ORDER BY last_activity_at DESC, thread_id DESC
                         LIMIT ?",
                    )
                    .bind(&cur.last_activity_at)
                    .bind(&cur.last_activity_at)
                    .bind(cur.thread_id.as_str())
                    .bind(fetch_limit)
                    .fetch_all(&self.pool)
                    .await
                }
                (Some(doc_id), Some(cur)) => {
                    sqlx::query(
                        "SELECT thread_id, document_id, document_title, document_deleted,
                                finding_id, pinned_finding_json, title, unread, streaming,
                                last_turn_snapshot_id, last_turn_draft_snapshot_id,
                                turn_count, created_at, last_activity_at
                         FROM agent_threads
                         WHERE document_id = ?
                           AND (last_activity_at < ?
                                OR (last_activity_at = ? AND thread_id < ?))
                         ORDER BY last_activity_at DESC, thread_id DESC
                         LIMIT ?",
                    )
                    .bind(doc_id.as_str())
                    .bind(&cur.last_activity_at)
                    .bind(&cur.last_activity_at)
                    .bind(cur.thread_id.as_str())
                    .bind(fetch_limit)
                    .fetch_all(&self.pool)
                    .await
                }
            }
            .map_err(|e| db_err(OP, None, &e))?;

            let has_more = rows.len() > limit;
            let mut items = Vec::with_capacity(limit.min(rows.len()));
            for row in rows.into_iter().take(limit) {
                items.push(decode_thread_row(&row, OP)?);
            }
            let next_cursor = if has_more {
                items.last().map(|last| {
                    ThreadCursor {
                        document_id: query.document_id,
                        last_activity_at: last.last_activity_at.clone(),
                        thread_id: last.id.clone(),
                    }
                    .encode()
                })
            } else {
                None
            };
            Ok(Page { items, next_cursor })
        })
    }

    fn create_thread(&self, input: NewThread) -> StoreFuture<'_, CreatedThread> {
        Box::pin(async move {
            const OP: Operation = Operation::CreateThread;
            let id_str = input.id.as_str().to_owned();
            let mut tx = self.begin_write(OP, Some(&id_str)).await?;

            if let Some(row) = sqlx::query(
                "SELECT thread_id, document_id, document_title, document_deleted,
                        finding_id, pinned_finding_json, title, unread, streaming,
                        last_turn_snapshot_id, last_turn_draft_snapshot_id,
                        turn_count, created_at, last_activity_at
                 FROM agent_threads
                 WHERE thread_id = ?",
            )
            .bind(&id_str)
            .fetch_optional(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(&id_str), &e))?
            {
                let existing = decode_thread_row(&row, OP)?;
                tx.commit(OP, Some(&id_str)).await?;
                return Ok(CreatedThread::Existing(existing));
            }

            if let Some(ref fid) = input.finding_id
                && let Some(row) = sqlx::query(
                    "SELECT thread_id, document_id, document_title, document_deleted,
                            finding_id, pinned_finding_json, title, unread, streaming,
                            last_turn_snapshot_id, last_turn_draft_snapshot_id,
                            turn_count, created_at, last_activity_at
                     FROM agent_threads
                     WHERE finding_id = ?",
                )
                .bind(fid.as_str())
                .fetch_optional(&mut **tx)
                .await
                .map_err(|e| db_err(OP, Some(&id_str), &e))?
            {
                let existing = decode_thread_row(&row, OP)?;
                tx.commit(OP, Some(&id_str)).await?;
                return Ok(CreatedThread::Existing(existing));
            }

            let now = self.next_timestamp();
            let pinned_json = input
                .pinned_finding
                .as_ref()
                .map(|p| to_json(&StoredPinnedFinding::from_domain(p), OP, Some(&id_str)))
                .transpose()?;

            sqlx::query(
                "INSERT INTO agent_threads (
                    thread_id, document_id, document_title, document_deleted,
                    finding_id, pinned_finding_json, title, unread, streaming,
                    last_turn_snapshot_id, last_turn_draft_snapshot_id,
                    turn_count, created_at, last_activity_at
                 ) VALUES (?, ?, ?, 0, ?, ?, ?, 0, 0, NULL, NULL, 0, ?, ?)",
            )
            .bind(&id_str)
            .bind(input.document_id.as_str())
            .bind(input.document_title.as_str())
            .bind(input.finding_id.as_ref().map(FindingId::as_str))
            .bind(&pinned_json)
            .bind(input.title.as_str())
            .bind(&now)
            .bind(&now)
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(&id_str), &e))?;

            if let Some(ref pinned) = input.pinned_finding {
                let mut snap_ids = BTreeSet::new();
                for p in &pinned.passages {
                    if let Some(ref snap_id) = p.snapshot_id {
                        snap_ids.insert(snap_id.clone());
                    }
                }
                add_snapshot_refs_tx(&mut tx, "thread", &id_str, &snap_ids, OP).await?;
            }

            tx.commit(OP, Some(&id_str)).await?;

            Ok(CreatedThread::New(Thread {
                id: input.id,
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
            }))
        })
    }

    fn get_thread(&self, id: ThreadId) -> StoreFuture<'_, Thread> {
        Box::pin(async move {
            const OP: Operation = Operation::GetThread;
            let row = sqlx::query(
                "SELECT thread_id, document_id, document_title, document_deleted,
                        finding_id, pinned_finding_json, title, unread, streaming,
                        last_turn_snapshot_id, last_turn_draft_snapshot_id,
                        turn_count, created_at, last_activity_at
                 FROM agent_threads
                 WHERE thread_id = ?",
            )
            .bind(id.as_str())
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| db_err(OP, Some(id.as_str()), &e))?
            .ok_or(StoreError::NotFound)?;

            decode_thread_row(&row, OP)
        })
    }

    fn list_turns(&self, id: ThreadId, page: PageQuery) -> StoreFuture<'_, Page<Turn>> {
        Box::pin(async move {
            const OP: Operation = Operation::ListTurns;
            let limit = resolve_page_limit(page.limit)?;
            let cursor = match page.cursor.as_deref() {
                Some(raw) => Some(TurnCursor::decode(raw, &id)?),
                None => None,
            };

            let exists: Option<i64> =
                sqlx::query_scalar("SELECT 1 FROM agent_threads WHERE thread_id = ?")
                    .bind(id.as_str())
                    .fetch_optional(&self.pool)
                    .await
                    .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
            if exists.is_none() {
                return Err(StoreError::NotFound);
            }

            let min_seq = i64::from(cursor.map_or(0, |c| c.sequence));
            let fetch_limit = i64::try_from(limit + 1).unwrap_or(i64::MAX);
            let rows = sqlx::query(
                "SELECT turn_id, thread_id, sequence, initiator, user_message, assistant_reply,
                        status, error_code, draft_snapshot_id, continued_against_current_draft,
                        selection_json, added_documents_json, what_it_read_json, audit_json,
                        created_at, completed_at, suggestion_outcome
                 FROM agent_turns
                 WHERE thread_id = ? AND sequence > ?
                 ORDER BY sequence ASC
                 LIMIT ?",
            )
            .bind(id.as_str())
            .bind(min_seq)
            .bind(fetch_limit)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;

            let has_more = rows.len() > limit;
            let mut items = Vec::with_capacity(limit.min(rows.len()));
            for row in rows.into_iter().take(limit) {
                items.push(decode_turn_row(&row, OP)?.turn);
            }
            let next_cursor = if has_more {
                items.last().map(|last| {
                    TurnCursor {
                        thread_id: id,
                        sequence: last.sequence,
                    }
                    .encode()
                })
            } else {
                None
            };
            Ok(Page { items, next_cursor })
        })
    }

    fn begin_turn(&self, input: NewTurn) -> StoreFuture<'_, Turn> {
        Box::pin(async move {
            const OP: Operation = Operation::BeginTurn;
            let thread_id_str = input.thread_id.as_str().to_owned();
            let mut tx = self.begin_write(OP, Some(&thread_id_str)).await?;

            let streaming: Option<i64> =
                sqlx::query_scalar("SELECT streaming FROM agent_threads WHERE thread_id = ?")
                    .bind(&thread_id_str)
                    .fetch_optional(&mut **tx)
                    .await
                    .map_err(|e| db_err(OP, Some(&thread_id_str), &e))?;
            let Some(streaming) = streaming else {
                return Err(StoreError::NotFound);
            };
            if streaming != 0 {
                return Err(StoreError::Conflict(Conflict::StreamActive));
            }

            let dup: Option<i64> =
                sqlx::query_scalar("SELECT 1 FROM agent_turns WHERE turn_id = ?")
                    .bind(input.id.as_str())
                    .fetch_optional(&mut **tx)
                    .await
                    .map_err(|e| db_err(OP, Some(&thread_id_str), &e))?;
            if dup.is_some() {
                return Err(StoreError::Conflict(Conflict::DuplicateTurn));
            }

            // Collect all required snapshots and verify presence before any writes.
            let mut required_snapshots = BTreeSet::new();
            required_snapshots.insert(input.document_snapshot_id.clone());
            required_snapshots.insert(input.draft_snapshot_id.clone());
            for added in &input.added_documents {
                required_snapshots.insert(added.snapshot_id.clone());
            }
            collect_what_it_read_snapshots(&input.what_it_read, &mut required_snapshots);

            let mut provided: BTreeMap<SnapshotId, Markdown> = BTreeMap::new();
            for md in input.snapshots {
                let snap_id = snapshot_id_of(md.as_str().as_bytes());
                provided.entry(snap_id).or_insert(md);
            }

            for snap_id in &required_snapshots {
                if !provided.contains_key(snap_id)
                    && !snapshot_exists_tx(&mut tx, snap_id, OP, Some(&thread_id_str)).await?
                {
                    return Err(StoreError::NotFound);
                }
            }

            let now = self.next_timestamp();
            for snap_id in &required_snapshots {
                if let Some(md) = provided.get(snap_id) {
                    insert_snapshot_if_missing_tx(&mut tx, snap_id, md, &now, OP).await?;
                }
            }

            let max_seq: i64 = sqlx::query_scalar(
                "SELECT COALESCE(MAX(sequence), 0) FROM agent_turns WHERE thread_id = ?",
            )
            .bind(&thread_id_str)
            .fetch_one(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(&thread_id_str), &e))?;
            let sequence = u32::try_from(max_seq + 1).unwrap_or(1);

            let turn = Turn {
                id: input.id.clone(),
                thread_id: input.thread_id.clone(),
                sequence,
                initiator: input.initiator,
                user_message: input.user_message,
                assistant_reply: String::new(),
                status: TurnStatus::Streaming,
                error_code: None,
                draft_snapshot_id: input.draft_snapshot_id,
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
                outcome: AuditOutcome::Failed,
                error_code: None,
                started_at: now.clone(),
                completed_at: None,
                metrics: None,
                cost_usd: None,
            };

            let selection_json = turn
                .selection
                .as_ref()
                .map(|s| {
                    to_json(
                        &StoredTurnSelection::from_domain(s),
                        OP,
                        Some(&thread_id_str),
                    )
                })
                .transpose()?;
            let stored_added: Vec<StoredTurnAddedDocument> = turn
                .added_documents
                .iter()
                .map(StoredTurnAddedDocument::from_domain)
                .collect();
            let added_json = to_json(&stored_added, OP, Some(&thread_id_str))?;
            let wir_json = to_json(
                &StoredWhatItRead::from_domain(&turn.what_it_read),
                OP,
                Some(&thread_id_str),
            )?;
            let audit_json = to_json(
                &StoredAuditRecord::from_domain(&audit),
                OP,
                Some(&thread_id_str),
            )?;

            sqlx::query(
                "INSERT INTO agent_turns (
                    turn_id, thread_id, sequence, initiator, user_message, assistant_reply,
                    status, error_code, draft_snapshot_id, continued_against_current_draft,
                    selection_json, added_documents_json, what_it_read_json, audit_json,
                    created_at, completed_at, suggestion_outcome
                 ) VALUES (?, ?, ?, ?, ?, '', 'streaming', NULL, ?, ?, ?, ?, ?, ?, ?, NULL, NULL)",
            )
            .bind(turn.id.as_str())
            .bind(&thread_id_str)
            .bind(i64::from(sequence))
            .bind(initiator_to_str(turn.initiator))
            .bind(&turn.user_message)
            .bind(turn.draft_snapshot_id.as_str())
            .bind(i64::from(turn.continued_against_current_draft))
            .bind(&selection_json)
            .bind(&added_json)
            .bind(&wir_json)
            .bind(&audit_json)
            .bind(&now)
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(&thread_id_str), &e))?;

            if let Some(title) = input.document_title {
                sqlx::query(
                    "UPDATE agent_threads
                     SET document_title = ?, streaming = 1, turn_count = ?, last_activity_at = ?
                     WHERE thread_id = ?",
                )
                .bind(title.as_str())
                .bind(i64::from(sequence))
                .bind(&now)
                .bind(&thread_id_str)
                .execute(&mut **tx)
                .await
                .map_err(|e| db_err(OP, Some(&thread_id_str), &e))?;
            } else {
                sqlx::query(
                    "UPDATE agent_threads
                     SET streaming = 1, turn_count = ?, last_activity_at = ?
                     WHERE thread_id = ?",
                )
                .bind(i64::from(sequence))
                .bind(&now)
                .bind(&thread_id_str)
                .execute(&mut **tx)
                .await
                .map_err(|e| db_err(OP, Some(&thread_id_str), &e))?;
            }

            add_snapshot_refs_tx(&mut tx, "thread", &thread_id_str, &required_snapshots, OP)
                .await?;

            tx.commit(OP, Some(&thread_id_str)).await?;
            Ok(turn)
        })
    }

    fn finish_turn(&self, update: TurnCompletion) -> StoreFuture<'_, Turn> {
        Box::pin(async move {
            const OP: Operation = Operation::FinishTurn;
            let thread_id_str = update.thread_id.as_str().to_owned();
            let mut tx = self.begin_write(OP, Some(&thread_id_str)).await?;

            let row = sqlx::query(
                "SELECT turn_id, thread_id, sequence, initiator, user_message, assistant_reply,
                        status, error_code, draft_snapshot_id, continued_against_current_draft,
                        selection_json, added_documents_json, what_it_read_json, audit_json,
                        created_at, completed_at, suggestion_outcome
                 FROM agent_turns
                 WHERE thread_id = ? AND turn_id = ? AND status = 'streaming'",
            )
            .bind(&thread_id_str)
            .bind(update.turn_id.as_str())
            .fetch_optional(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(&thread_id_str), &e))?
            .ok_or(StoreError::NotFound)?;

            let mut existing = decode_turn_row(&row, OP)?;
            let now = self.next_timestamp();
            let outcome = match update.status {
                TurnStatus::Completed => StoredAuditOutcome::Completed,
                TurnStatus::Stopped => StoredAuditOutcome::Stopped,
                TurnStatus::Failed | TurnStatus::Streaming => StoredAuditOutcome::Failed,
            };

            let mut stored_audit = StoredAuditRecord::from_domain(&existing.audit);
            stored_audit.what_it_read = StoredWhatItRead::from_domain(&update.what_it_read);
            stored_audit.prompt_digest = update.prompt_digest;
            stored_audit.outcome = outcome;
            stored_audit.error_code = update.error_code.map(StoredErrorCode::from_domain);
            stored_audit.completed_at = Some(now.clone());
            stored_audit.metrics = update
                .metrics
                .as_ref()
                .map(crate::serde_dto::StoredReplyMetrics::from_domain);
            stored_audit.cost_usd = update.cost_usd;

            let wir_json = to_json(
                &StoredWhatItRead::from_domain(&update.what_it_read),
                OP,
                Some(&thread_id_str),
            )?;
            let audit_json = to_json(&stored_audit, OP, Some(&thread_id_str))?;

            sqlx::query(
                "UPDATE agent_turns
                 SET assistant_reply = ?, status = ?, error_code = ?,
                     what_it_read_json = ?, audit_json = ?, completed_at = ?
                 WHERE turn_id = ?",
            )
            .bind(&update.assistant_reply)
            .bind(turn_status_to_str(update.status))
            .bind(update.error_code.map(error_code_to_str))
            .bind(&wir_json)
            .bind(&audit_json)
            .bind(&now)
            .bind(update.turn_id.as_str())
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(&thread_id_str), &e))?;

            let update_snapshots =
                matches!(update.status, TurnStatus::Completed | TurnStatus::Stopped);
            let mark_unread = update.status == TurnStatus::Completed;

            if update_snapshots {
                sqlx::query(
                    "UPDATE agent_threads
                     SET streaming = 0,
                         last_activity_at = ?,
                         last_turn_snapshot_id = ?,
                         last_turn_draft_snapshot_id = ?,
                         unread = CASE WHEN ? THEN 1 ELSE unread END
                     WHERE thread_id = ?",
                )
                .bind(&now)
                .bind(update.document_snapshot_id.as_str())
                .bind(update.draft_snapshot_id.as_str())
                .bind(mark_unread)
                .bind(&thread_id_str)
                .execute(&mut **tx)
                .await
                .map_err(|e| db_err(OP, Some(&thread_id_str), &e))?;
            } else {
                sqlx::query(
                    "UPDATE agent_threads
                     SET streaming = 0, last_activity_at = ?
                     WHERE thread_id = ?",
                )
                .bind(&now)
                .bind(&thread_id_str)
                .execute(&mut **tx)
                .await
                .map_err(|e| db_err(OP, Some(&thread_id_str), &e))?;
            }

            let mut refs = BTreeSet::new();
            refs.insert(update.document_snapshot_id);
            refs.insert(update.draft_snapshot_id);
            collect_what_it_read_snapshots(&update.what_it_read, &mut refs);
            add_snapshot_refs_tx(&mut tx, "thread", &thread_id_str, &refs, OP).await?;

            tx.commit(OP, Some(&thread_id_str)).await?;

            existing.turn.assistant_reply = update.assistant_reply;
            existing.turn.status = update.status;
            existing.turn.error_code = update.error_code;
            existing.turn.what_it_read = update.what_it_read;
            existing.turn.completed_at = Some(now);
            Ok(existing.turn)
        })
    }

    fn mark_thread_read(&self, id: ThreadId, read: bool) -> StoreFuture<'_, Thread> {
        Box::pin(async move {
            const OP: Operation = Operation::MarkThreadRead;
            let mut tx = self.begin_write(OP, Some(id.as_str())).await?;

            let res = sqlx::query("UPDATE agent_threads SET unread = ? WHERE thread_id = ?")
                .bind(i64::from(!read))
                .bind(id.as_str())
                .execute(&mut **tx)
                .await
                .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
            if res.rows_affected() == 0 {
                return Err(StoreError::NotFound);
            }

            let row = sqlx::query(
                "SELECT thread_id, document_id, document_title, document_deleted,
                        finding_id, pinned_finding_json, title, unread, streaming,
                        last_turn_snapshot_id, last_turn_draft_snapshot_id,
                        turn_count, created_at, last_activity_at
                 FROM agent_threads
                 WHERE thread_id = ?",
            )
            .bind(id.as_str())
            .fetch_one(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;

            let thread = decode_thread_row(&row, OP)?;
            tx.commit(OP, Some(id.as_str())).await?;
            Ok(thread)
        })
    }

    fn thread_audit(&self, id: ThreadId) -> StoreFuture<'_, Vec<TurnAudit>> {
        Box::pin(async move {
            const OP: Operation = Operation::ThreadAudit;
            let exists: Option<i64> =
                sqlx::query_scalar("SELECT 1 FROM agent_threads WHERE thread_id = ?")
                    .bind(id.as_str())
                    .fetch_optional(&self.pool)
                    .await
                    .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
            if exists.is_none() {
                return Err(StoreError::NotFound);
            }

            let rows = sqlx::query(
                "SELECT turn_id, sequence, audit_json
                 FROM agent_turns
                 WHERE thread_id = ?
                 ORDER BY sequence ASC",
            )
            .bind(id.as_str())
            .fetch_all(&self.pool)
            .await
            .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;

            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let turn_id_str: String = row
                    .try_get("turn_id")
                    .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
                let sequence: i64 = row
                    .try_get("sequence")
                    .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
                let audit_json: String = row
                    .try_get("audit_json")
                    .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;

                let turn_id = TurnId::parse(&turn_id_str)
                    .map_err(|_| StoreError::internal(OP, Some(id.as_str()), Cause::Corrupt))?;
                let stored: StoredAuditRecord = parse_json(&audit_json, OP, Some(id.as_str()))?;
                let audit = stored
                    .to_domain()
                    .ok_or_else(|| StoreError::internal(OP, Some(id.as_str()), Cause::Corrupt))?;
                out.push(TurnAudit {
                    turn_id,
                    sequence: u32::try_from(sequence).unwrap_or(1),
                    audit,
                });
            }
            Ok(out)
        })
    }

    fn delete_thread(&self, id: ThreadId) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            const OP: Operation = Operation::DeleteThread;
            let mut tx = self.begin_write(OP, Some(id.as_str())).await?;

            let res = sqlx::query("DELETE FROM agent_threads WHERE thread_id = ?")
                .bind(id.as_str())
                .execute(&mut **tx)
                .await
                .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
            if res.rows_affected() == 0 {
                return Err(StoreError::NotFound);
            }

            release_snapshot_refs_except_tx(
                &mut tx,
                &[("thread", id.as_str().to_owned())],
                &BTreeMap::new(),
                OP,
                Some(id.as_str()),
            )
            .await?;

            tx.commit(OP, Some(id.as_str())).await?;
            Ok(())
        })
    }

    fn list_document_findings(&self, document_id: ItemId) -> StoreFuture<'_, DocumentFindings> {
        Box::pin(async move {
            const OP: Operation = Operation::ListDocumentFindings;
            let rows = sqlx::query(
                "SELECT finding_id, document_id, agent, category, confidence, note,
                        passages_json, what_it_read_json, audit_json, created_at, acted_recorded
                 FROM agent_findings
                 WHERE document_id = ?
                 ORDER BY rowid ASC",
            )
            .bind(document_id.as_str())
            .fetch_all(&self.pool)
            .await
            .map_err(|e| db_err(OP, Some(document_id.as_str()), &e))?;

            let mut items = Vec::with_capacity(rows.len());
            for row in rows {
                items.push(decode_finding_row(&row, OP)?.finding);
            }
            Ok(DocumentFindings {
                items,
                reader_reaction: None,
            })
        })
    }

    fn replace_document_findings(&self, update: FindingsUpdate) -> StoreFuture<'_, Vec<Finding>> {
        Box::pin(async move {
            const OP: Operation = Operation::ReplaceDocumentFindings;
            let doc_id = update.document_id.clone();
            let mut tx = self.begin_write(OP, Some(doc_id.as_str())).await?;

            // Validate and insert required snapshots first.
            let mut provided: BTreeMap<SnapshotId, Markdown> = BTreeMap::new();
            for md in update.snapshots {
                let snap_id = snapshot_id_of(md.as_str().as_bytes());
                provided.entry(snap_id).or_insert(md);
            }
            let mut required_snapshots = BTreeSet::new();
            for entry in &update.findings {
                required_snapshots.extend(collect_finding_snapshots(
                    &entry.finding.passages,
                    &entry.finding.what_it_read,
                    &entry.audit,
                ));
            }
            for snap_id in &required_snapshots {
                if !provided.contains_key(snap_id)
                    && !snapshot_exists_tx(&mut tx, snap_id, OP, Some(doc_id.as_str())).await?
                {
                    return Err(StoreError::NotFound);
                }
            }
            for snap_id in &required_snapshots {
                if let Some(md) = provided.get(snap_id) {
                    let ts = self.next_timestamp();
                    insert_snapshot_if_missing_tx(&mut tx, snap_id, md, &ts, OP).await?;
                }
            }

            // Prune reviewed_hashes if active_passage_hashes is provided.
            let active_set: Option<BTreeSet<&str>> = update
                .active_passage_hashes
                .as_ref()
                .map(|hashes| hashes.iter().map(String::as_str).collect());
            if let Some(ref active) = active_set {
                let rh_rows = sqlx::query(
                    "SELECT passage_content_hash, agent, prompt_version
                     FROM agent_reviewed_hashes
                     WHERE document_id = ?",
                )
                .bind(doc_id.as_str())
                .fetch_all(&mut **tx)
                .await
                .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?;
                for row in rh_rows {
                    let hash: String = row
                        .try_get("passage_content_hash")
                        .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?;
                    if !active.contains(hash.as_str()) {
                        let agent: String = row
                            .try_get("agent")
                            .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?;
                        let pv: String = row
                            .try_get("prompt_version")
                            .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?;
                        sqlx::query(
                            "DELETE FROM agent_reviewed_hashes
                             WHERE document_id = ? AND passage_content_hash = ? AND agent = ? AND prompt_version = ?",
                        )
                        .bind(doc_id.as_str())
                        .bind(&hash)
                        .bind(&agent)
                        .bind(&pv)
                        .execute(&mut **tx)
                        .await
                        .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?;
                    }
                }
            }

            let existing_rows = sqlx::query(
                "SELECT finding_id, document_id, agent, category, confidence, note,
                        passages_json, what_it_read_json, audit_json, created_at, acted_recorded
                 FROM agent_findings
                 WHERE document_id = ?
                 ORDER BY rowid ASC",
            )
            .bind(doc_id.as_str())
            .fetch_all(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?;

            let mut existing_findings = Vec::with_capacity(existing_rows.len());
            for row in existing_rows {
                existing_findings.push(decode_finding_row(&row, OP)?);
            }

            let replaced_agents: BTreeSet<&str> = if update.replaced_agents.is_empty() {
                BackgroundAgent::PAUSE_AGENTS
                    .iter()
                    .map(|a| a.as_str())
                    .collect()
            } else {
                update.replaced_agents.iter().map(|a| a.as_str()).collect()
            };
            let replaced_hashes: Option<BTreeSet<&str>> = update
                .replaced_passage_hashes
                .as_ref()
                .map(|hashes| hashes.iter().map(String::as_str).collect());

            let previously_acted_ids: BTreeSet<FindingId> = existing_findings
                .iter()
                .filter(|f| f.acted_recorded)
                .map(|f| f.finding.id.clone())
                .collect();

            let mut removed_ids: Vec<FindingId> = Vec::new();
            let mut kept: Vec<FindingWithAudit> = Vec::with_capacity(existing_findings.len());
            for existing in existing_findings {
                let primary_hash = existing
                    .finding
                    .passages
                    .first()
                    .map(|p| p.content_hash.as_str())
                    .unwrap_or_default();
                let stale_passage = active_set
                    .as_ref()
                    .is_some_and(|active| !active.contains(primary_hash));
                let agent_matches = replaced_agents.contains(existing.finding.agent.as_str());
                let passage_matches = replaced_hashes
                    .as_ref()
                    .is_none_or(|hashes| hashes.contains(primary_hash));
                if stale_passage || (agent_matches && passage_matches) {
                    removed_ids.push(existing.finding.id);
                } else {
                    kept.push(existing);
                }
            }

            let dismissal_rows = sqlx::query(
                "SELECT agent, quote_sha256 FROM agent_dismissals WHERE document_id = ?",
            )
            .bind(doc_id.as_str())
            .fetch_all(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?;
            let mut dismissed_keys: BTreeSet<(String, String)> = BTreeSet::new();
            for row in dismissal_rows {
                let agent: String = row
                    .try_get("agent")
                    .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?;
                let qhash: String = row
                    .try_get("quote_sha256")
                    .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?;
                dismissed_keys.insert((agent, qhash));
            }

            let mut added_owners: Vec<(FindingId, BTreeSet<SnapshotId>)> = Vec::new();
            for mut item in update.findings {
                let dismissed = item.finding.passages.iter().any(|p| {
                    let qhash = quote_sha256_of(&p.quote);
                    dismissed_keys.contains(&(item.finding.agent.as_str().to_owned(), qhash))
                });
                if dismissed {
                    continue;
                }
                if item.finding.created_at.is_empty() {
                    item.finding.created_at = self.next_timestamp();
                }
                if let Some(pos) = kept.iter().position(|f| f.finding.id == item.finding.id) {
                    kept.remove(pos);
                    removed_ids.push(item.finding.id.clone());
                }
                if previously_acted_ids.contains(&item.finding.id) {
                    item.acted_recorded = true;
                }
                let snap_ids = collect_finding_snapshots(
                    &item.finding.passages,
                    &item.finding.what_it_read,
                    &item.audit,
                );
                added_owners.push((item.finding.id.clone(), snap_ids));
                kept.push(item);
            }

            // Claim snapshot ownership for newly added findings before releasing removed ones.
            for (fid, snap_ids) in &added_owners {
                let owner_id = finding_owner_id(&doc_id, fid);
                add_snapshot_refs_tx(&mut tx, "finding", &owner_id, snap_ids, OP).await?;
            }

            let mut retained_owners: BTreeMap<(&str, String), BTreeSet<SnapshotId>> =
                BTreeMap::new();
            for item in &kept {
                let snap_ids = collect_finding_snapshots(
                    &item.finding.passages,
                    &item.finding.what_it_read,
                    &item.audit,
                );
                retained_owners
                    .entry(("finding", finding_owner_id(&doc_id, &item.finding.id)))
                    .or_default()
                    .extend(snap_ids);
            }

            sqlx::query("DELETE FROM agent_findings WHERE document_id = ?")
                .bind(doc_id.as_str())
                .execute(&mut **tx)
                .await
                .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?;

            for item in &kept {
                let stored_passages: Vec<StoredFindingPassage> = item
                    .finding
                    .passages
                    .iter()
                    .map(StoredFindingPassage::from_domain)
                    .collect();
                let passages_json = to_json(&stored_passages, OP, Some(item.finding.id.as_str()))?;
                let wir_json = to_json(
                    &StoredWhatItRead::from_domain(&item.finding.what_it_read),
                    OP,
                    Some(item.finding.id.as_str()),
                )?;
                let audit_json = to_json(
                    &StoredAuditRecord::from_domain(&item.audit),
                    OP,
                    Some(item.finding.id.as_str()),
                )?;
                sqlx::query(
                    "INSERT INTO agent_findings (
                        document_id, finding_id, agent, category, confidence, note,
                        passages_json, what_it_read_json, audit_json, created_at, acted_recorded
                     ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(doc_id.as_str())
                .bind(item.finding.id.as_str())
                .bind(item.finding.agent.as_str())
                .bind(item.finding.category.as_str())
                .bind(item.finding.confidence)
                .bind(&item.finding.note)
                .bind(&passages_json)
                .bind(&wir_json)
                .bind(&audit_json)
                .bind(&item.finding.created_at)
                .bind(i64::from(item.acted_recorded))
                .execute(&mut **tx)
                .await
                .map_err(|e| db_err(OP, Some(item.finding.id.as_str()), &e))?;
            }

            let removed_owners: Vec<(&str, String)> = removed_ids
                .iter()
                .map(|fid| ("finding", finding_owner_id(&doc_id, fid)))
                .collect();
            release_snapshot_refs_except_tx(
                &mut tx,
                &removed_owners,
                &retained_owners,
                OP,
                Some(doc_id.as_str()),
            )
            .await?;

            tx.commit(OP, Some(doc_id.as_str())).await?;
            Ok(kept.into_iter().map(|f| f.finding).collect())
        })
    }

    fn finding_audit(&self, id: FindingId) -> StoreFuture<'_, AuditRecord> {
        Box::pin(async move {
            const OP: Operation = Operation::FindingAudit;
            let raw: Option<String> = sqlx::query_scalar(
                "SELECT audit_json
                 FROM agent_findings
                 WHERE finding_id = ?
                 ORDER BY document_id ASC
                 LIMIT 1",
            )
            .bind(id.as_str())
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
            let raw = raw.ok_or(StoreError::NotFound)?;
            let stored: StoredAuditRecord = parse_json(&raw, OP, Some(id.as_str()))?;
            stored
                .to_domain()
                .ok_or_else(|| StoreError::internal(OP, Some(id.as_str()), Cause::Corrupt))
        })
    }

    fn delete_finding(&self, id: FindingId) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            const OP: Operation = Operation::DeleteFinding;
            let mut tx = self.begin_write(OP, Some(id.as_str())).await?;

            let doc_rows =
                sqlx::query("SELECT document_id FROM agent_findings WHERE finding_id = ?")
                    .bind(id.as_str())
                    .fetch_all(&mut **tx)
                    .await
                    .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
            if doc_rows.is_empty() {
                return Err(StoreError::NotFound);
            }
            let mut removed_owners: Vec<(&str, String)> = Vec::with_capacity(doc_rows.len());
            for row in doc_rows {
                let doc_id: String = row
                    .try_get("document_id")
                    .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
                removed_owners.push(("finding", finding_owner_id_str(&doc_id, id.as_str())));
            }

            sqlx::query("DELETE FROM agent_findings WHERE finding_id = ?")
                .bind(id.as_str())
                .execute(&mut **tx)
                .await
                .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;

            release_snapshot_refs_except_tx(
                &mut tx,
                &removed_owners,
                &BTreeMap::new(),
                OP,
                Some(id.as_str()),
            )
            .await?;

            tx.commit(OP, Some(id.as_str())).await?;
            Ok(())
        })
    }

    fn list_dismissals(&self, document_id: ItemId) -> StoreFuture<'_, Vec<Dismissal>> {
        Box::pin(async move {
            const OP: Operation = Operation::ListDismissals;
            let rows = sqlx::query(
                "SELECT dismissal_id, document_id, agent, quote, quote_sha256, dismissed_at
                 FROM agent_dismissals
                 WHERE document_id = ?
                 ORDER BY rowid ASC",
            )
            .bind(document_id.as_str())
            .fetch_all(&self.pool)
            .await
            .map_err(|e| db_err(OP, Some(document_id.as_str()), &e))?;

            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let id_str: String = row
                    .try_get("dismissal_id")
                    .map_err(|e| db_err(OP, Some(document_id.as_str()), &e))?;
                let agent_str: String = row
                    .try_get("agent")
                    .map_err(|e| db_err(OP, Some(&id_str), &e))?;
                let quote: String = row
                    .try_get("quote")
                    .map_err(|e| db_err(OP, Some(&id_str), &e))?;
                let quote_sha256: String = row
                    .try_get("quote_sha256")
                    .map_err(|e| db_err(OP, Some(&id_str), &e))?;
                let dismissed_at: String = row
                    .try_get("dismissed_at")
                    .map_err(|e| db_err(OP, Some(&id_str), &e))?;
                out.push(Dismissal {
                    id: DismissalId::parse(&id_str)
                        .map_err(|_| StoreError::internal(OP, Some(&id_str), Cause::Corrupt))?,
                    document_id: document_id.clone(),
                    agent: BackgroundAgent::parse(&agent_str)
                        .ok_or_else(|| StoreError::internal(OP, Some(&id_str), Cause::Corrupt))?,
                    quote,
                    quote_sha256,
                    dismissed_at,
                });
            }
            Ok(out)
        })
    }

    fn create_dismissal(&self, input: NewDismissal) -> StoreFuture<'_, CreatedDismissal> {
        Box::pin(async move {
            const OP: Operation = Operation::CreateDismissal;
            let doc_id = input.document_id.clone();
            let mut tx = self.begin_write(OP, Some(doc_id.as_str())).await?;

            if let Some(row) = sqlx::query(
                "SELECT dismissal_id, agent, quote, quote_sha256, dismissed_at
                 FROM agent_dismissals
                 WHERE dismissal_id = ?
                    OR (document_id = ? AND agent = ? AND quote_sha256 = ?)",
            )
            .bind(input.id.as_str())
            .bind(doc_id.as_str())
            .bind(input.agent.as_str())
            .bind(&input.quote_sha256)
            .fetch_optional(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?
            {
                let id_str: String = row
                    .try_get("dismissal_id")
                    .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?;
                let agent_str: String = row
                    .try_get("agent")
                    .map_err(|e| db_err(OP, Some(&id_str), &e))?;
                let quote: String = row
                    .try_get("quote")
                    .map_err(|e| db_err(OP, Some(&id_str), &e))?;
                let quote_sha256: String = row
                    .try_get("quote_sha256")
                    .map_err(|e| db_err(OP, Some(&id_str), &e))?;
                let dismissed_at: String = row
                    .try_get("dismissed_at")
                    .map_err(|e| db_err(OP, Some(&id_str), &e))?;
                let existing = Dismissal {
                    id: DismissalId::parse(&id_str)
                        .map_err(|_| StoreError::internal(OP, Some(&id_str), Cause::Corrupt))?,
                    document_id: doc_id.clone(),
                    agent: BackgroundAgent::parse(&agent_str)
                        .ok_or_else(|| StoreError::internal(OP, Some(&id_str), Cause::Corrupt))?,
                    quote,
                    quote_sha256,
                    dismissed_at,
                };
                tx.commit(OP, Some(doc_id.as_str())).await?;
                return Ok(CreatedDismissal::Existing(existing));
            }

            let now = self.next_timestamp();
            sqlx::query(
                "INSERT INTO agent_dismissals
                 (dismissal_id, document_id, agent, quote, quote_sha256, dismissed_at)
                 VALUES (?, ?, ?, ?, ?, ?)",
            )
            .bind(input.id.as_str())
            .bind(doc_id.as_str())
            .bind(input.agent.as_str())
            .bind(&input.quote)
            .bind(&input.quote_sha256)
            .bind(&now)
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?;

            let rows = sqlx::query(
                "SELECT finding_id, document_id, agent, category, confidence, note,
                        passages_json, what_it_read_json, audit_json, created_at, acted_recorded
                 FROM agent_findings
                 WHERE document_id = ? AND agent = ?",
            )
            .bind(doc_id.as_str())
            .bind(input.agent.as_str())
            .fetch_all(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(doc_id.as_str()), &e))?;

            let mut removed_owners: Vec<(&str, String)> = Vec::new();
            let mut dismissed_records: Vec<(AbTrialMode, BackgroundAgent, AbVariant)> = Vec::new();
            for row in rows {
                let item = decode_finding_row(&row, OP)?;
                let matches = item
                    .finding
                    .passages
                    .iter()
                    .any(|p| quote_sha256_of(&p.quote) == input.quote_sha256);
                if matches {
                    sqlx::query(
                        "DELETE FROM agent_findings WHERE document_id = ? AND finding_id = ?",
                    )
                    .bind(doc_id.as_str())
                    .bind(item.finding.id.as_str())
                    .execute(&mut **tx)
                    .await
                    .map_err(|e| db_err(OP, Some(item.finding.id.as_str()), &e))?;
                    removed_owners.push(("finding", finding_owner_id(&doc_id, &item.finding.id)));
                    if !item.acted_recorded {
                        let variant = AbVariant::from_what_it_read(
                            &item.finding.what_it_read,
                            item.audit.prompt_digest.as_deref(),
                            None,
                        );
                        dismissed_records.push((
                            item.finding.agent.trial_mode(),
                            item.finding.agent,
                            variant,
                        ));
                    }
                }
            }

            release_snapshot_refs_except_tx(
                &mut tx,
                &removed_owners,
                &BTreeMap::new(),
                OP,
                Some(doc_id.as_str()),
            )
            .await?;

            if !dismissed_records.is_empty() {
                let mut stats = load_ab_stats_conn(&mut tx, OP).await?;
                for (mode, agent_kind, variant) in dismissed_records {
                    update_finding_outcome_stats(
                        &mut stats.finding_outcomes,
                        mode,
                        agent_kind,
                        &variant,
                        0,
                        1,
                        &now,
                    );
                }
                save_ab_stats_tx(&mut tx, &stats, OP).await?;
            }

            tx.commit(OP, Some(doc_id.as_str())).await?;
            Ok(CreatedDismissal::New(Dismissal {
                id: input.id,
                document_id: doc_id,
                agent: input.agent,
                quote: input.quote,
                quote_sha256: input.quote_sha256,
                dismissed_at: now,
            }))
        })
    }

    fn delete_dismissal(&self, document_id: ItemId, id: DismissalId) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            const OP: Operation = Operation::DeleteDismissal;
            let mut tx = self.begin_write(OP, Some(id.as_str())).await?;
            let res = sqlx::query(
                "DELETE FROM agent_dismissals WHERE document_id = ? AND dismissal_id = ?",
            )
            .bind(document_id.as_str())
            .bind(id.as_str())
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
            if res.rows_affected() == 0 {
                return Err(StoreError::NotFound);
            }
            tx.commit(OP, Some(id.as_str())).await?;
            Ok(())
        })
    }

    fn reviewed_hashes(&self, document_id: ItemId) -> StoreFuture<'_, Vec<ReviewedPassageHash>> {
        Box::pin(async move {
            const OP: Operation = Operation::ReviewedHashes;
            let rows = sqlx::query(
                "SELECT passage_content_hash, agent, prompt_version, reviewed_at
                 FROM agent_reviewed_hashes
                 WHERE document_id = ?
                 ORDER BY passage_content_hash ASC, agent ASC, prompt_version ASC",
            )
            .bind(document_id.as_str())
            .fetch_all(&self.pool)
            .await
            .map_err(|e| db_err(OP, Some(document_id.as_str()), &e))?;

            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let passage_content_hash: String = row
                    .try_get("passage_content_hash")
                    .map_err(|e| db_err(OP, Some(document_id.as_str()), &e))?;
                let agent_str: String = row
                    .try_get("agent")
                    .map_err(|e| db_err(OP, Some(document_id.as_str()), &e))?;
                let prompt_version: String = row
                    .try_get("prompt_version")
                    .map_err(|e| db_err(OP, Some(document_id.as_str()), &e))?;
                let reviewed_at: String = row
                    .try_get("reviewed_at")
                    .map_err(|e| db_err(OP, Some(document_id.as_str()), &e))?;
                out.push(ReviewedPassageHash {
                    document_id: document_id.clone(),
                    passage_content_hash,
                    agent: BackgroundAgent::parse(&agent_str).ok_or_else(|| {
                        StoreError::internal(OP, Some(document_id.as_str()), Cause::Corrupt)
                    })?,
                    prompt_version,
                    reviewed_at,
                });
            }
            Ok(out)
        })
    }

    fn record_reviewed_hashes(
        &self,
        document_id: ItemId,
        hashes: Vec<ReviewedPassageHash>,
        active_passage_hashes: Option<Vec<String>>,
    ) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            const OP: Operation = Operation::RecordReviewedHashes;
            let mut tx = self.begin_write(OP, Some(document_id.as_str())).await?;

            if let Some(ref active) = active_passage_hashes {
                let active_set: BTreeSet<&str> = active.iter().map(String::as_str).collect();
                let existing = sqlx::query(
                    "SELECT passage_content_hash, agent, prompt_version
                     FROM agent_reviewed_hashes
                     WHERE document_id = ?",
                )
                .bind(document_id.as_str())
                .fetch_all(&mut **tx)
                .await
                .map_err(|e| db_err(OP, Some(document_id.as_str()), &e))?;
                for row in existing {
                    let hash: String = row
                        .try_get("passage_content_hash")
                        .map_err(|e| db_err(OP, Some(document_id.as_str()), &e))?;
                    if !active_set.contains(hash.as_str()) {
                        let agent: String = row
                            .try_get("agent")
                            .map_err(|e| db_err(OP, Some(document_id.as_str()), &e))?;
                        let pv: String = row
                            .try_get("prompt_version")
                            .map_err(|e| db_err(OP, Some(document_id.as_str()), &e))?;
                        sqlx::query(
                            "DELETE FROM agent_reviewed_hashes
                             WHERE document_id = ? AND passage_content_hash = ? AND agent = ? AND prompt_version = ?",
                        )
                        .bind(document_id.as_str())
                        .bind(&hash)
                        .bind(&agent)
                        .bind(&pv)
                        .execute(&mut **tx)
                        .await
                        .map_err(|e| db_err(OP, Some(document_id.as_str()), &e))?;
                    }
                }
            }

            for mut entry in hashes {
                if entry.reviewed_at.is_empty() {
                    entry.reviewed_at = self.next_timestamp();
                }
                sqlx::query(
                    "INSERT INTO agent_reviewed_hashes
                     (document_id, passage_content_hash, agent, prompt_version, reviewed_at)
                     VALUES (?, ?, ?, ?, ?)
                     ON CONFLICT(document_id, passage_content_hash, agent, prompt_version)
                     DO UPDATE SET reviewed_at = excluded.reviewed_at",
                )
                .bind(document_id.as_str())
                .bind(&entry.passage_content_hash)
                .bind(entry.agent.as_str())
                .bind(&entry.prompt_version)
                .bind(&entry.reviewed_at)
                .execute(&mut **tx)
                .await
                .map_err(|e| db_err(OP, Some(document_id.as_str()), &e))?;
            }

            tx.commit(OP, Some(document_id.as_str())).await?;
            Ok(())
        })
    }

    fn get_settings(&self) -> StoreFuture<'_, AgentSettings> {
        Box::pin(async move {
            let mut conn = self
                .pool
                .acquire()
                .await
                .map_err(|e| db_err(Operation::GetSettings, None, &e))?;
            load_settings_conn(&mut conn, Operation::GetSettings).await
        })
    }

    fn replace_settings(&self, settings: AgentSettings) -> StoreFuture<'_, AgentSettings> {
        Box::pin(async move {
            const OP: Operation = Operation::ReplaceSettings;
            let mut tx = self.begin_write(OP, None).await?;
            save_settings_tx(&mut tx, &settings, OP).await?;
            tx.commit(OP, None).await?;
            Ok(settings)
        })
    }

    fn get_ab_stats(&self) -> StoreFuture<'_, AbStats> {
        Box::pin(async move {
            let mut conn = self
                .pool
                .acquire()
                .await
                .map_err(|e| db_err(Operation::GetAbStats, None, &e))?;
            load_ab_stats_conn(&mut conn, Operation::GetAbStats).await
        })
    }

    fn record_ab_outcome(&self, input: NewAbOutcome) -> StoreFuture<'_, AbStats> {
        Box::pin(async move {
            const OP: Operation = Operation::RecordAbOutcome;
            let mut tx = self.begin_write(OP, None).await?;
            let now = self.next_timestamp();

            let mut stats = load_ab_stats_conn(&mut tx, OP).await?;
            let (base_w, base_l, base_t, chal_w, chal_l, chal_t) = match input.outcome {
                AbOutcome::Baseline => (1, 0, 0, 0, 1, 0),
                AbOutcome::Challenger => (0, 1, 0, 1, 0, 0),
                AbOutcome::Tie => (0, 0, 1, 0, 0, 1),
            };
            update_variant_stats(
                &mut stats.variants,
                input.mode,
                &input.baseline,
                base_w,
                base_l,
                base_t,
                input.baseline_first_token_ms,
                input.baseline_total_ms,
            );
            update_variant_stats(
                &mut stats.variants,
                input.mode,
                &input.challenger,
                chal_w,
                chal_l,
                chal_t,
                input.challenger_first_token_ms,
                input.challenger_total_ms,
            );
            update_matchup_stats(&mut stats.matchups, &input, &now);
            save_ab_stats_tx(&mut tx, &stats, OP).await?;

            if let Some(ref trial_id) = input.trial_id {
                let mut settings = load_settings_conn(&mut tx, OP).await?;
                if let Some(ref mut trial) = settings.active_ab_trial
                    && trial.trial_id == *trial_id
                {
                    trial.completed_samples = trial.completed_samples.saturating_add(1);
                    if trial.active {
                        if trial
                            .max_samples
                            .is_some_and(|max| trial.completed_samples >= max)
                        {
                            trial.active = false;
                            trial.ended_reason = Some(AbTrialEndedReason::CountReached);
                            trial.ended_at = Some(now);
                        } else if trial
                            .ends_at
                            .as_deref()
                            .is_some_and(|ends| now.as_str() >= ends)
                        {
                            trial.active = false;
                            trial.ended_reason = Some(AbTrialEndedReason::PeriodEnded);
                            trial.ended_at = Some(now);
                        }
                    }
                    save_settings_tx(&mut tx, &settings, OP).await?;
                }
            }

            tx.commit(OP, None).await?;
            Ok(stats)
        })
    }

    fn record_finding_acted(
        &self,
        finding_id: FindingId,
        fallback_prompts: FindingFallbackPrompts,
    ) -> StoreFuture<'_, AbStats> {
        Box::pin(async move {
            const OP: Operation = Operation::RecordFindingActed;
            let mut tx = self.begin_write(OP, Some(finding_id.as_str())).await?;

            let rows = sqlx::query(
                "SELECT finding_id, document_id, agent, category, confidence, note,
                        passages_json, what_it_read_json, audit_json, created_at, acted_recorded
                 FROM agent_findings
                 WHERE finding_id = ?
                 ORDER BY document_id ASC",
            )
            .bind(finding_id.as_str())
            .fetch_all(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(finding_id.as_str()), &e))?;
            if rows.is_empty() {
                return Err(StoreError::NotFound);
            }

            let mut decoded = Vec::with_capacity(rows.len());
            for row in &rows {
                decoded.push(decode_finding_row(row, OP)?);
            }
            let mut stats = load_ab_stats_conn(&mut tx, OP).await?;
            if decoded.iter().any(|item| item.acted_recorded) {
                sqlx::query("UPDATE agent_findings SET acted_recorded = 1 WHERE finding_id = ?")
                    .bind(finding_id.as_str())
                    .execute(&mut **tx)
                    .await
                    .map_err(|e| db_err(OP, Some(finding_id.as_str()), &e))?;
                tx.commit(OP, Some(finding_id.as_str())).await?;
                return Ok(stats);
            }

            let item = &decoded[0];
            let mode = item.finding.agent.trial_mode();
            let variant = AbVariant::from_what_it_read(
                &item.finding.what_it_read,
                item.audit.prompt_digest.as_deref(),
                fallback_prompts.for_mode(mode),
            );
            let now = self.next_timestamp();
            update_finding_outcome_stats(
                &mut stats.finding_outcomes,
                mode,
                item.finding.agent,
                &variant,
                1,
                0,
                &now,
            );

            sqlx::query("UPDATE agent_findings SET acted_recorded = 1 WHERE finding_id = ?")
                .bind(finding_id.as_str())
                .execute(&mut **tx)
                .await
                .map_err(|e| db_err(OP, Some(finding_id.as_str()), &e))?;
            save_ab_stats_tx(&mut tx, &stats, OP).await?;

            tx.commit(OP, Some(finding_id.as_str())).await?;
            Ok(stats)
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
            const OP: Operation = Operation::RecordTurnSuggestionOutcome;
            let mut tx = self.begin_write(OP, Some(thread_id.as_str())).await?;

            let row = sqlx::query(
                "SELECT turn_id, thread_id, sequence, initiator, user_message, assistant_reply,
                        status, error_code, draft_snapshot_id, continued_against_current_draft,
                        selection_json, added_documents_json, what_it_read_json, audit_json,
                        created_at, completed_at, suggestion_outcome
                 FROM agent_turns
                 WHERE thread_id = ? AND turn_id = ?",
            )
            .bind(thread_id.as_str())
            .bind(turn_id.as_str())
            .fetch_optional(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(thread_id.as_str()), &e))?
            .ok_or(StoreError::NotFound)?;

            let item = decode_turn_row(&row, OP)?;
            if item.turn.status != TurnStatus::Completed {
                return Err(StoreError::Conflict(Conflict::StreamActive));
            }
            let mut stats = load_ab_stats_conn(&mut tx, OP).await?;
            if item.suggestion_outcome == Some(outcome) {
                tx.commit(OP, Some(thread_id.as_str())).await?;
                return Ok(stats);
            }

            let fb = fallback_prompt
                .as_ref()
                .map(|(n, d)| (n.as_str(), d.as_str()));
            let variant = AbVariant::from_what_it_read(
                &item.turn.what_it_read,
                item.audit.prompt_digest.as_deref(),
                fb,
            );
            let now = self.next_timestamp();
            update_suggestion_outcome_stats(
                &mut stats.suggestion_outcomes,
                AbTrialMode::Conversation,
                &variant,
                item.suggestion_outcome,
                outcome,
                &now,
            );

            sqlx::query("UPDATE agent_turns SET suggestion_outcome = ? WHERE turn_id = ?")
                .bind(outcome.as_str())
                .bind(turn_id.as_str())
                .execute(&mut **tx)
                .await
                .map_err(|e| db_err(OP, Some(thread_id.as_str()), &e))?;
            save_ab_stats_tx(&mut tx, &stats, OP).await?;

            tx.commit(OP, Some(thread_id.as_str())).await?;
            Ok(stats)
        })
    }

    fn list_artifact_book_roots(&self) -> StoreFuture<'_, Vec<ItemId>> {
        Box::pin(async move {
            const OP: Operation = Operation::ListArtifactBookRoots;
            let rows = sqlx::query(
                "SELECT book_root_id FROM agent_artifact_slices
                 UNION
                 SELECT book_root_id FROM agent_artifact_overrides
                 UNION
                 SELECT book_root_id FROM agent_artifact_suppressions
                 UNION
                 SELECT book_root_id FROM agent_open_thread_states
                 ORDER BY book_root_id ASC",
            )
            .fetch_all(&self.pool)
            .await
            .map_err(|e| db_err(OP, None, &e))?;

            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let raw: String = row
                    .try_get("book_root_id")
                    .map_err(|e| db_err(OP, None, &e))?;
                out.push(
                    ItemId::parse(&raw)
                        .map_err(|_| StoreError::internal(OP, Some(&raw), Cause::Corrupt))?,
                );
            }
            Ok(out)
        })
    }

    fn list_artifact_slices(
        &self,
        book_root_id: ItemId,
        kind: Option<ArtifactKind>,
    ) -> StoreFuture<'_, Vec<ArtifactSlice>> {
        Box::pin(async move {
            const OP: Operation = Operation::ListArtifactSlices;
            let rows = match kind {
                Some(k) => {
                    sqlx::query(
                        "SELECT book_root_id, document_id, artifact_kind, content_hash,
                                extracted_at, what_it_read_json, audit_json, entries_json
                         FROM agent_artifact_slices
                         WHERE book_root_id = ? AND artifact_kind = ?
                         ORDER BY document_id ASC, artifact_kind ASC",
                    )
                    .bind(book_root_id.as_str())
                    .bind(k.as_str())
                    .fetch_all(&self.pool)
                    .await
                }
                None => {
                    sqlx::query(
                        "SELECT book_root_id, document_id, artifact_kind, content_hash,
                                extracted_at, what_it_read_json, audit_json, entries_json
                         FROM agent_artifact_slices
                         WHERE book_root_id = ?
                         ORDER BY document_id ASC, artifact_kind ASC",
                    )
                    .bind(book_root_id.as_str())
                    .fetch_all(&self.pool)
                    .await
                }
            }
            .map_err(|e| db_err(OP, Some(book_root_id.as_str()), &e))?;

            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                out.push(decode_slice_row(&row, OP)?);
            }
            Ok(out)
        })
    }

    fn replace_artifact_slice(&self, mut slice: ArtifactSlice) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            const OP: Operation = Operation::ReplaceArtifactSlice;
            let doc_id_str = slice.document_id.as_str().to_owned();
            let mut tx = self.begin_write(OP, Some(&doc_id_str)).await?;

            if slice.extracted_at.is_empty() {
                slice.extracted_at = self.next_timestamp();
            }
            for entry in &mut slice.entries {
                entry.entry_id = artifact_entry_id_of(
                    &slice.book_root_id,
                    slice.artifact_kind,
                    &entry.entry_key,
                );
            }
            upsert_slice_tx(&mut tx, &slice, OP).await?;
            rebuild_book_entry_refs_tx(&mut tx, &slice.book_root_id, OP).await?;

            tx.commit(OP, Some(&doc_id_str)).await?;
            Ok(())
        })
    }

    fn list_artifact_overlays(&self, book_root_id: ItemId) -> StoreFuture<'_, ArtifactOverlays> {
        Box::pin(async move {
            let mut conn = self.pool.acquire().await.map_err(|e| {
                db_err(
                    Operation::ListArtifactOverlays,
                    Some(book_root_id.as_str()),
                    &e,
                )
            })?;
            load_overlays_conn(&mut conn, &book_root_id, Operation::ListArtifactOverlays).await
        })
    }

    fn resolve_artifact_entry(
        &self,
        entry_id: &ArtifactEntryId,
    ) -> StoreFuture<'_, ArtifactEntryRef> {
        let entry_id = entry_id.clone();
        Box::pin(async move {
            const OP: Operation = Operation::ResolveArtifactEntry;
            let row = sqlx::query(
                "SELECT book_root_id, artifact_kind, entry_key
                 FROM agent_artifact_entry_refs
                 WHERE entry_id = ?",
            )
            .bind(entry_id.as_str())
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| db_err(OP, Some(entry_id.as_str()), &e))?
            .ok_or(StoreError::NotFound)?;

            let book_str: String = row
                .try_get("book_root_id")
                .map_err(|e| db_err(OP, Some(entry_id.as_str()), &e))?;
            let kind_str: String = row
                .try_get("artifact_kind")
                .map_err(|e| db_err(OP, Some(entry_id.as_str()), &e))?;
            let entry_key: String = row
                .try_get("entry_key")
                .map_err(|e| db_err(OP, Some(entry_id.as_str()), &e))?;

            Ok(ArtifactEntryRef {
                entry_id: entry_id.clone(),
                book_root_id: ItemId::parse(&book_str).map_err(|_| {
                    StoreError::internal(OP, Some(entry_id.as_str()), Cause::Corrupt)
                })?,
                artifact_kind: ArtifactKind::parse(&kind_str).ok_or_else(|| {
                    StoreError::internal(OP, Some(entry_id.as_str()), Cause::Corrupt)
                })?,
                entry_key,
            })
        })
    }

    fn replace_artifact_override(&self, mut entry: ArtifactOverride) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            const OP: Operation = Operation::ReplaceArtifactOverride;
            let entry_id =
                artifact_entry_id_of(&entry.book_root_id, entry.artifact_kind, &entry.entry_key);
            if entry.edited_at.is_empty() {
                entry.edited_at = self.next_timestamp();
            }
            let entry_id_str = entry_id.as_str().to_owned();
            let mut tx = self.begin_write(OP, Some(&entry_id_str)).await?;

            // Editing lifts any prior deletion suppression on the same key.
            sqlx::query(
                "DELETE FROM agent_artifact_suppressions
                 WHERE book_root_id = ? AND artifact_kind = ? AND entry_key = ?",
            )
            .bind(entry.book_root_id.as_str())
            .bind(entry.artifact_kind.as_str())
            .bind(&entry.entry_key)
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(&entry_id_str), &e))?;

            let fields_json = to_json(&entry.fields, OP, Some(&entry_id_str))?;
            sqlx::query(
                "INSERT INTO agent_artifact_overrides
                 (book_root_id, artifact_kind, entry_key, entry_id, title, fields_json, edited_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(book_root_id, artifact_kind, entry_key) DO UPDATE SET
                     entry_id = excluded.entry_id,
                     title = excluded.title,
                     fields_json = excluded.fields_json,
                     edited_at = excluded.edited_at",
            )
            .bind(entry.book_root_id.as_str())
            .bind(entry.artifact_kind.as_str())
            .bind(&entry.entry_key)
            .bind(&entry_id_str)
            .bind(&entry.title)
            .bind(&fields_json)
            .bind(&entry.edited_at)
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(&entry_id_str), &e))?;

            sqlx::query(
                "INSERT OR REPLACE INTO agent_artifact_entry_refs
                 (entry_id, book_root_id, artifact_kind, entry_key)
                 VALUES (?, ?, ?, ?)",
            )
            .bind(&entry_id_str)
            .bind(entry.book_root_id.as_str())
            .bind(entry.artifact_kind.as_str())
            .bind(&entry.entry_key)
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(&entry_id_str), &e))?;

            tx.commit(OP, Some(&entry_id_str)).await?;
            Ok(())
        })
    }

    fn delete_artifact_override(&self, entry_id: &ArtifactEntryId) -> StoreFuture<'_, ()> {
        let entry_id = entry_id.clone();
        Box::pin(async move {
            const OP: Operation = Operation::DeleteArtifactOverride;
            let mut tx = self.begin_write(OP, Some(entry_id.as_str())).await?;

            let book_str: Option<String> = sqlx::query_scalar(
                "SELECT book_root_id FROM agent_artifact_overrides WHERE entry_id = ?",
            )
            .bind(entry_id.as_str())
            .fetch_optional(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(entry_id.as_str()), &e))?;

            let Some(book_str) = book_str else {
                return Err(StoreError::NotFound);
            };
            let book_root_id = ItemId::parse(&book_str)
                .map_err(|_| StoreError::internal(OP, Some(entry_id.as_str()), Cause::Corrupt))?;

            sqlx::query("DELETE FROM agent_artifact_overrides WHERE entry_id = ?")
                .bind(entry_id.as_str())
                .execute(&mut **tx)
                .await
                .map_err(|e| db_err(OP, Some(entry_id.as_str()), &e))?;

            rebuild_book_entry_refs_tx(&mut tx, &book_root_id, OP).await?;
            tx.commit(OP, Some(entry_id.as_str())).await?;
            Ok(())
        })
    }

    fn suppress_artifact_entry(&self, mut suppression: ArtifactSuppression) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            const OP: Operation = Operation::SuppressArtifactEntry;
            let entry_id = artifact_entry_id_of(
                &suppression.book_root_id,
                suppression.artifact_kind,
                &suppression.entry_key,
            );
            if suppression.deleted_at.is_empty() {
                suppression.deleted_at = self.next_timestamp();
            }
            let entry_id_str = entry_id.as_str().to_owned();
            let mut tx = self.begin_write(OP, Some(&entry_id_str)).await?;

            sqlx::query(
                "DELETE FROM agent_artifact_overrides
                 WHERE book_root_id = ? AND artifact_kind = ? AND entry_key = ?",
            )
            .bind(suppression.book_root_id.as_str())
            .bind(suppression.artifact_kind.as_str())
            .bind(&suppression.entry_key)
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(&entry_id_str), &e))?;

            let mut citations: BTreeSet<SuppressedCitation> =
                suppression.suppressed_citations.into_iter().collect();
            if let Some(existing_json) = sqlx::query_scalar::<_, String>(
                "SELECT suppressed_citations_json
                 FROM agent_artifact_suppressions
                 WHERE book_root_id = ? AND artifact_kind = ? AND entry_key = ?",
            )
            .bind(suppression.book_root_id.as_str())
            .bind(suppression.artifact_kind.as_str())
            .bind(&suppression.entry_key)
            .fetch_optional(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(&entry_id_str), &e))?
            {
                let existing: Vec<StoredSuppressedCitation> =
                    parse_json(&existing_json, OP, Some(&entry_id_str))?;
                for c in existing {
                    if let Some(dom) = c.to_domain() {
                        citations.insert(dom);
                    }
                }
            }

            let stored_cites: Vec<StoredSuppressedCitation> = citations
                .iter()
                .map(StoredSuppressedCitation::from_domain)
                .collect();
            let cites_json = to_json(&stored_cites, OP, Some(&entry_id_str))?;

            sqlx::query(
                "INSERT INTO agent_artifact_suppressions
                 (book_root_id, artifact_kind, entry_key, entry_id, suppressed_citations_json, deleted_at)
                 VALUES (?, ?, ?, ?, ?, ?)
                 ON CONFLICT(book_root_id, artifact_kind, entry_key) DO UPDATE SET
                     entry_id = excluded.entry_id,
                     suppressed_citations_json = excluded.suppressed_citations_json,
                     deleted_at = excluded.deleted_at",
            )
            .bind(suppression.book_root_id.as_str())
            .bind(suppression.artifact_kind.as_str())
            .bind(&suppression.entry_key)
            .bind(&entry_id_str)
            .bind(&cites_json)
            .bind(&suppression.deleted_at)
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(&entry_id_str), &e))?;

            sqlx::query(
                "INSERT OR REPLACE INTO agent_artifact_entry_refs
                 (entry_id, book_root_id, artifact_kind, entry_key)
                 VALUES (?, ?, ?, ?)",
            )
            .bind(&entry_id_str)
            .bind(suppression.book_root_id.as_str())
            .bind(suppression.artifact_kind.as_str())
            .bind(&suppression.entry_key)
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(&entry_id_str), &e))?;

            tx.commit(OP, Some(&entry_id_str)).await?;
            Ok(())
        })
    }

    fn replace_open_thread_state(&self, mut state: OpenThreadState) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            const OP: Operation = Operation::ReplaceOpenThreadState;
            let entry_id = artifact_entry_id_of(
                &state.book_root_id,
                ArtifactKind::OpenThreads,
                &state.entry_key,
            );
            if state.updated_at.is_empty() {
                state.updated_at = self.next_timestamp();
            }
            let entry_id_str = entry_id.as_str().to_owned();
            let mut tx = self.begin_write(OP, Some(&entry_id_str)).await?;

            sqlx::query(
                "INSERT INTO agent_open_thread_states
                 (book_root_id, entry_key, entry_id, status, updated_at)
                 VALUES (?, ?, ?, ?, ?)
                 ON CONFLICT(book_root_id, entry_key) DO UPDATE SET
                     entry_id = excluded.entry_id,
                     status = excluded.status,
                     updated_at = excluded.updated_at",
            )
            .bind(state.book_root_id.as_str())
            .bind(&state.entry_key)
            .bind(&entry_id_str)
            .bind(state.status.as_str())
            .bind(&state.updated_at)
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(&entry_id_str), &e))?;

            sqlx::query(
                "INSERT OR REPLACE INTO agent_artifact_entry_refs
                 (entry_id, book_root_id, artifact_kind, entry_key)
                 VALUES (?, ?, ?, ?)",
            )
            .bind(&entry_id_str)
            .bind(state.book_root_id.as_str())
            .bind(ArtifactKind::OpenThreads.as_str())
            .bind(&state.entry_key)
            .execute(&mut **tx)
            .await
            .map_err(|e| db_err(OP, Some(&entry_id_str), &e))?;

            tx.commit(OP, Some(&entry_id_str)).await?;
            Ok(())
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
            const OP: Operation = Operation::OnItemsMoved;
            let mut tx = self.begin_write(OP, None).await?;
            on_items_moved_tx(&mut tx, &moves, &retired).await?;
            tx.commit(OP, None).await?;
            Ok(())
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
            const OP: Operation = Operation::OnDocumentsDeleted;
            let mut tx = self.begin_write(OP, None).await?;
            on_documents_deleted_tx(&mut tx, &docs, &roots).await?;
            tx.commit(OP, None).await?;
            Ok(())
        })
    }

    fn export_agent_state(&self) -> StoreFuture<'_, AgentStateDump> {
        Box::pin(async move {
            const OP: Operation = Operation::ExportAgentState;
            let mut conn = self
                .pool
                .acquire()
                .await
                .map_err(|e| db_err(OP, None, &e))?;

            // 1. Snapshots ordered by snapshot_id ASC.
            let snap_rows = sqlx::query(
                "SELECT snapshot_id, content, word_count, byte_length, created_at
                 FROM agent_snapshots
                 ORDER BY snapshot_id ASC",
            )
            .fetch_all(&mut *conn)
            .await
            .map_err(|e| db_err(OP, None, &e))?;
            let mut snapshots = Vec::with_capacity(snap_rows.len());
            for row in snap_rows {
                let id_str: String = row
                    .try_get("snapshot_id")
                    .map_err(|e| db_err(OP, None, &e))?;
                let content: String = row
                    .try_get("content")
                    .map_err(|e| db_err(OP, Some(&id_str), &e))?;
                let word_count: i64 = row
                    .try_get("word_count")
                    .map_err(|e| db_err(OP, Some(&id_str), &e))?;
                let byte_length: i64 = row
                    .try_get("byte_length")
                    .map_err(|e| db_err(OP, Some(&id_str), &e))?;
                let created_at: String = row
                    .try_get("created_at")
                    .map_err(|e| db_err(OP, Some(&id_str), &e))?;
                snapshots.push(TextSnapshot {
                    snapshot_id: SnapshotId::parse(&id_str)
                        .map_err(|_| StoreError::internal(OP, Some(&id_str), Cause::Corrupt))?,
                    content: Markdown::parse(content)
                        .map_err(|_| StoreError::internal(OP, Some(&id_str), Cause::Corrupt))?,
                    word_count: u32::try_from(word_count).unwrap_or(u32::MAX),
                    byte_length: u32::try_from(byte_length).unwrap_or(u32::MAX),
                    created_at,
                });
            }

            // 2. Threads ordered by thread_id ASC, turns by sequence ASC.
            let thread_rows = sqlx::query(
                "SELECT thread_id, document_id, document_title, document_deleted,
                        finding_id, pinned_finding_json, title, unread, streaming,
                        last_turn_snapshot_id, last_turn_draft_snapshot_id,
                        turn_count, created_at, last_activity_at
                 FROM agent_threads
                 ORDER BY thread_id ASC",
            )
            .fetch_all(&mut *conn)
            .await
            .map_err(|e| db_err(OP, None, &e))?;
            let mut threads = Vec::with_capacity(thread_rows.len());
            for row in thread_rows {
                let thread = decode_thread_row(&row, OP)?;
                let turn_rows = sqlx::query(
                    "SELECT turn_id, thread_id, sequence, initiator, user_message, assistant_reply,
                            status, error_code, draft_snapshot_id, continued_against_current_draft,
                            selection_json, added_documents_json, what_it_read_json, audit_json,
                            created_at, completed_at, suggestion_outcome
                     FROM agent_turns
                     WHERE thread_id = ?
                     ORDER BY sequence ASC",
                )
                .bind(thread.id.as_str())
                .fetch_all(&mut *conn)
                .await
                .map_err(|e| db_err(OP, Some(thread.id.as_str()), &e))?;
                let mut turns = Vec::with_capacity(turn_rows.len());
                for trow in turn_rows {
                    turns.push(decode_turn_row(&trow, OP)?);
                }
                threads.push(ThreadDump { thread, turns });
            }

            // 3. Per-document findings, dismissals, and reviewed hashes.
            let doc_rows = sqlx::query(
                "SELECT document_id FROM agent_findings
                 UNION
                 SELECT document_id FROM agent_dismissals
                 UNION
                 SELECT document_id FROM agent_reviewed_hashes
                 ORDER BY document_id ASC",
            )
            .fetch_all(&mut *conn)
            .await
            .map_err(|e| db_err(OP, None, &e))?;
            let mut findings = Vec::with_capacity(doc_rows.len());
            for drow in doc_rows {
                let doc_str: String = drow
                    .try_get("document_id")
                    .map_err(|e| db_err(OP, None, &e))?;
                let doc_id = ItemId::parse(&doc_str)
                    .map_err(|_| StoreError::internal(OP, Some(&doc_str), Cause::Corrupt))?;

                let f_rows = sqlx::query(
                    "SELECT finding_id, document_id, agent, category, confidence, note,
                            passages_json, what_it_read_json, audit_json, created_at, acted_recorded
                     FROM agent_findings
                     WHERE document_id = ?
                     ORDER BY rowid ASC",
                )
                .bind(&doc_str)
                .fetch_all(&mut *conn)
                .await
                .map_err(|e| db_err(OP, Some(&doc_str), &e))?;
                let mut doc_findings = Vec::with_capacity(f_rows.len());
                for row in f_rows {
                    doc_findings.push(decode_finding_row(&row, OP)?);
                }

                let d_rows = sqlx::query(
                    "SELECT dismissal_id, agent, quote, quote_sha256, dismissed_at
                     FROM agent_dismissals
                     WHERE document_id = ?
                     ORDER BY rowid ASC",
                )
                .bind(&doc_str)
                .fetch_all(&mut *conn)
                .await
                .map_err(|e| db_err(OP, Some(&doc_str), &e))?;
                let mut dismissals = Vec::with_capacity(d_rows.len());
                for row in d_rows {
                    let id_str: String = row
                        .try_get("dismissal_id")
                        .map_err(|e| db_err(OP, Some(&doc_str), &e))?;
                    let agent_str: String = row
                        .try_get("agent")
                        .map_err(|e| db_err(OP, Some(&id_str), &e))?;
                    dismissals.push(Dismissal {
                        id: DismissalId::parse(&id_str)
                            .map_err(|_| StoreError::internal(OP, Some(&id_str), Cause::Corrupt))?,
                        document_id: doc_id.clone(),
                        agent: BackgroundAgent::parse(&agent_str).ok_or_else(|| {
                            StoreError::internal(OP, Some(&id_str), Cause::Corrupt)
                        })?,
                        quote: row
                            .try_get("quote")
                            .map_err(|e| db_err(OP, Some(&id_str), &e))?,
                        quote_sha256: row
                            .try_get("quote_sha256")
                            .map_err(|e| db_err(OP, Some(&id_str), &e))?,
                        dismissed_at: row
                            .try_get("dismissed_at")
                            .map_err(|e| db_err(OP, Some(&id_str), &e))?,
                    });
                }

                let rh_rows = sqlx::query(
                    "SELECT passage_content_hash, agent, prompt_version, reviewed_at
                     FROM agent_reviewed_hashes
                     WHERE document_id = ?
                     ORDER BY passage_content_hash ASC, agent ASC, prompt_version ASC",
                )
                .bind(&doc_str)
                .fetch_all(&mut *conn)
                .await
                .map_err(|e| db_err(OP, Some(&doc_str), &e))?;
                let mut reviewed_hashes = Vec::with_capacity(rh_rows.len());
                for row in rh_rows {
                    let agent_str: String = row
                        .try_get("agent")
                        .map_err(|e| db_err(OP, Some(&doc_str), &e))?;
                    reviewed_hashes.push(ReviewedPassageHash {
                        document_id: doc_id.clone(),
                        passage_content_hash: row
                            .try_get("passage_content_hash")
                            .map_err(|e| db_err(OP, Some(&doc_str), &e))?,
                        agent: BackgroundAgent::parse(&agent_str).ok_or_else(|| {
                            StoreError::internal(OP, Some(&doc_str), Cause::Corrupt)
                        })?,
                        prompt_version: row
                            .try_get("prompt_version")
                            .map_err(|e| db_err(OP, Some(&doc_str), &e))?,
                        reviewed_at: row
                            .try_get("reviewed_at")
                            .map_err(|e| db_err(OP, Some(&doc_str), &e))?,
                    });
                }

                findings.push(DocumentFindingsDump {
                    document_id: doc_id,
                    findings: doc_findings,
                    dismissals,
                    reviewed_hashes,
                });
            }

            // 4. Book-scoped living artifacts.
            let book_rows = sqlx::query(
                "SELECT book_root_id FROM agent_artifact_slices
                 UNION
                 SELECT book_root_id FROM agent_artifact_overrides
                 UNION
                 SELECT book_root_id FROM agent_artifact_suppressions
                 UNION
                 SELECT book_root_id FROM agent_open_thread_states
                 ORDER BY book_root_id ASC",
            )
            .fetch_all(&mut *conn)
            .await
            .map_err(|e| db_err(OP, None, &e))?;

            let mut artifacts = Vec::new();
            for brow in book_rows {
                let root_str: String = brow
                    .try_get("book_root_id")
                    .map_err(|e| db_err(OP, None, &e))?;
                let book_root_id = ItemId::parse(&root_str)
                    .map_err(|_| StoreError::internal(OP, Some(&root_str), Cause::Corrupt))?;
                let s_rows = sqlx::query(
                    "SELECT book_root_id, document_id, artifact_kind, content_hash,
                            extracted_at, what_it_read_json, audit_json, entries_json
                     FROM agent_artifact_slices
                     WHERE book_root_id = ?
                     ORDER BY document_id ASC, artifact_kind ASC",
                )
                .bind(&root_str)
                .fetch_all(&mut *conn)
                .await
                .map_err(|e| db_err(OP, Some(&root_str), &e))?;
                let mut slices = Vec::with_capacity(s_rows.len());
                for row in s_rows {
                    slices.push(decode_slice_row(&row, OP)?);
                }
                let overlays = load_overlays_conn(&mut conn, &book_root_id, OP).await?;
                if !slices.is_empty()
                    || !overlays.overrides.is_empty()
                    || !overlays.suppressions.is_empty()
                    || !overlays.open_thread_states.is_empty()
                {
                    artifacts.push(BookArtifactsDump {
                        book_root_id,
                        slices,
                        overlays,
                    });
                }
            }

            let settings = load_settings_conn(&mut conn, OP).await?;
            let ab_stats = load_ab_stats_conn(&mut conn, OP).await?;

            Ok(AgentStateDump {
                snapshots,
                threads,
                findings,
                artifacts,
                settings,
                ab_stats,
            })
        })
    }

    fn import_agent_state(&self, dump: AgentStateDump) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            const OP: Operation = Operation::ImportAgentState;

            // Verify every snapshot digest before starting the write transaction.
            for snap in &dump.snapshots {
                if snapshot_id_of(snap.content.as_str().as_bytes()) != snap.snapshot_id {
                    return Err(StoreError::internal(
                        OP,
                        Some(snap.snapshot_id.as_str()),
                        Cause::Corrupt,
                    ));
                }
            }

            let mut tx = self.begin_write(OP, None).await?;

            for snap in dump.snapshots {
                self.observe_timestamp(&snap.created_at);
                sqlx::query(
                    "INSERT OR IGNORE INTO agent_snapshots
                     (snapshot_id, content, word_count, byte_length, created_at)
                     VALUES (?, ?, ?, ?, ?)",
                )
                .bind(snap.snapshot_id.as_str())
                .bind(snap.content.as_str())
                .bind(i64::from(snap.word_count))
                .bind(i64::from(snap.byte_length))
                .bind(&snap.created_at)
                .execute(&mut **tx)
                .await
                .map_err(|e| db_err(OP, Some(snap.snapshot_id.as_str()), &e))?;
            }

            for thread_dump in dump.threads {
                let thread = thread_dump.thread;
                let tid = thread.id.as_str().to_owned();
                self.observe_timestamp(&thread.last_activity_at);

                let pinned_json = thread
                    .pinned_finding
                    .as_ref()
                    .map(|p| to_json(&StoredPinnedFinding::from_domain(p), OP, Some(&tid)))
                    .transpose()?;

                sqlx::query(
                    "INSERT OR REPLACE INTO agent_threads (
                        thread_id, document_id, document_title, document_deleted,
                        finding_id, pinned_finding_json, title, unread, streaming,
                        last_turn_snapshot_id, last_turn_draft_snapshot_id,
                        turn_count, created_at, last_activity_at
                     ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(&tid)
                .bind(thread.document_id.as_str())
                .bind(thread.document_title.as_str())
                .bind(i64::from(thread.document_deleted))
                .bind(thread.finding_id.as_ref().map(FindingId::as_str))
                .bind(&pinned_json)
                .bind(thread.title.as_str())
                .bind(i64::from(thread.unread))
                .bind(i64::from(thread.streaming))
                .bind(
                    thread
                        .last_turn_document_snapshot_id
                        .as_ref()
                        .map(SnapshotId::as_str),
                )
                .bind(
                    thread
                        .last_turn_draft_snapshot_id
                        .as_ref()
                        .map(SnapshotId::as_str),
                )
                .bind(i64::from(thread.turn_count))
                .bind(&thread.created_at)
                .bind(&thread.last_activity_at)
                .execute(&mut **tx)
                .await
                .map_err(|e| db_err(OP, Some(&tid), &e))?;

                let mut thread_snaps = BTreeSet::new();
                if let Some(ref s) = thread.last_turn_document_snapshot_id {
                    thread_snaps.insert(s.clone());
                }
                if let Some(ref s) = thread.last_turn_draft_snapshot_id {
                    thread_snaps.insert(s.clone());
                }
                if let Some(ref pinned) = thread.pinned_finding {
                    for p in &pinned.passages {
                        if let Some(ref s) = p.snapshot_id {
                            thread_snaps.insert(s.clone());
                        }
                    }
                }

                for turn_entry in thread_dump.turns {
                    let t = turn_entry.turn;
                    thread_snaps.insert(t.draft_snapshot_id.clone());
                    for added in &t.added_documents {
                        thread_snaps.insert(added.snapshot_id.clone());
                    }
                    collect_what_it_read_snapshots(&t.what_it_read, &mut thread_snaps);
                    collect_what_it_read_snapshots(
                        &turn_entry.audit.what_it_read,
                        &mut thread_snaps,
                    );

                    let selection_json = t
                        .selection
                        .as_ref()
                        .map(|s| to_json(&StoredTurnSelection::from_domain(s), OP, Some(&tid)))
                        .transpose()?;
                    let stored_added: Vec<StoredTurnAddedDocument> = t
                        .added_documents
                        .iter()
                        .map(StoredTurnAddedDocument::from_domain)
                        .collect();
                    let added_json = to_json(&stored_added, OP, Some(&tid))?;
                    let wir_json = to_json(
                        &StoredWhatItRead::from_domain(&t.what_it_read),
                        OP,
                        Some(&tid),
                    )?;
                    let audit_json = to_json(
                        &StoredAuditRecord::from_domain(&turn_entry.audit),
                        OP,
                        Some(&tid),
                    )?;

                    sqlx::query(
                        "INSERT OR REPLACE INTO agent_turns (
                            turn_id, thread_id, sequence, initiator, user_message, assistant_reply,
                            status, error_code, draft_snapshot_id, continued_against_current_draft,
                            selection_json, added_documents_json, what_it_read_json, audit_json,
                            created_at, completed_at, suggestion_outcome
                         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    )
                    .bind(t.id.as_str())
                    .bind(&tid)
                    .bind(i64::from(t.sequence))
                    .bind(initiator_to_str(t.initiator))
                    .bind(&t.user_message)
                    .bind(&t.assistant_reply)
                    .bind(turn_status_to_str(t.status))
                    .bind(t.error_code.map(error_code_to_str))
                    .bind(t.draft_snapshot_id.as_str())
                    .bind(i64::from(t.continued_against_current_draft))
                    .bind(&selection_json)
                    .bind(&added_json)
                    .bind(&wir_json)
                    .bind(&audit_json)
                    .bind(&t.created_at)
                    .bind(&t.completed_at)
                    .bind(turn_entry.suggestion_outcome.map(SuggestionOutcome::as_str))
                    .execute(&mut **tx)
                    .await
                    .map_err(|e| db_err(OP, Some(t.id.as_str()), &e))?;
                }

                add_snapshot_refs_tx(&mut tx, "thread", &tid, &thread_snaps, OP).await?;
            }

            for doc_dump in dump.findings {
                let doc_id_str = doc_dump.document_id.as_str().to_owned();
                for f in doc_dump.findings {
                    self.observe_timestamp(&f.finding.created_at);
                    let fid = f.finding.id.as_str().to_owned();
                    let stored_passages: Vec<StoredFindingPassage> = f
                        .finding
                        .passages
                        .iter()
                        .map(StoredFindingPassage::from_domain)
                        .collect();
                    let passages_json = to_json(&stored_passages, OP, Some(&fid))?;
                    let wir_json = to_json(
                        &StoredWhatItRead::from_domain(&f.finding.what_it_read),
                        OP,
                        Some(&fid),
                    )?;
                    let audit_json =
                        to_json(&StoredAuditRecord::from_domain(&f.audit), OP, Some(&fid))?;

                    sqlx::query(
                        "INSERT OR REPLACE INTO agent_findings (
                            document_id, finding_id, agent, category, confidence, note,
                            passages_json, what_it_read_json, audit_json, created_at, acted_recorded
                         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    )
                    .bind(&doc_id_str)
                    .bind(&fid)
                    .bind(f.finding.agent.as_str())
                    .bind(f.finding.category.as_str())
                    .bind(f.finding.confidence)
                    .bind(&f.finding.note)
                    .bind(&passages_json)
                    .bind(&wir_json)
                    .bind(&audit_json)
                    .bind(&f.finding.created_at)
                    .bind(i64::from(f.acted_recorded))
                    .execute(&mut **tx)
                    .await
                    .map_err(|e| db_err(OP, Some(&fid), &e))?;

                    let snap_ids = collect_finding_snapshots(
                        &f.finding.passages,
                        &f.finding.what_it_read,
                        &f.audit,
                    );
                    let owner_id = finding_owner_id_str(&doc_id_str, &fid);
                    add_snapshot_refs_tx(&mut tx, "finding", &owner_id, &snap_ids, OP).await?;
                }

                for d in doc_dump.dismissals {
                    sqlx::query(
                        "INSERT OR REPLACE INTO agent_dismissals
                         (dismissal_id, document_id, agent, quote, quote_sha256, dismissed_at)
                         VALUES (?, ?, ?, ?, ?, ?)",
                    )
                    .bind(d.id.as_str())
                    .bind(&doc_id_str)
                    .bind(d.agent.as_str())
                    .bind(&d.quote)
                    .bind(&d.quote_sha256)
                    .bind(&d.dismissed_at)
                    .execute(&mut **tx)
                    .await
                    .map_err(|e| db_err(OP, Some(d.id.as_str()), &e))?;
                }

                for h in doc_dump.reviewed_hashes {
                    sqlx::query(
                        "INSERT OR REPLACE INTO agent_reviewed_hashes
                         (document_id, passage_content_hash, agent, prompt_version, reviewed_at)
                         VALUES (?, ?, ?, ?, ?)",
                    )
                    .bind(&doc_id_str)
                    .bind(&h.passage_content_hash)
                    .bind(h.agent.as_str())
                    .bind(&h.prompt_version)
                    .bind(&h.reviewed_at)
                    .execute(&mut **tx)
                    .await
                    .map_err(|e| db_err(OP, Some(&doc_id_str), &e))?;
                }
            }

            for book_dump in dump.artifacts {
                let book_root_id = book_dump.book_root_id;
                for mut slice in book_dump.slices {
                    slice.book_root_id = book_root_id.clone();
                    self.observe_timestamp(&slice.extracted_at);
                    for entry in &mut slice.entries {
                        entry.entry_id = artifact_entry_id_of(
                            &book_root_id,
                            slice.artifact_kind,
                            &entry.entry_key,
                        );
                    }
                    upsert_slice_tx(&mut tx, &slice, OP).await?;
                }

                let mut overlays = book_dump.overlays;
                for ov in &mut overlays.overrides {
                    ov.book_root_id = book_root_id.clone();
                    ov.entry_id =
                        artifact_entry_id_of(&book_root_id, ov.artifact_kind, &ov.entry_key);
                    self.observe_timestamp(&ov.edited_at);
                }
                for sup in &mut overlays.suppressions {
                    sup.book_root_id = book_root_id.clone();
                    sup.entry_id =
                        artifact_entry_id_of(&book_root_id, sup.artifact_kind, &sup.entry_key);
                    self.observe_timestamp(&sup.deleted_at);
                }
                for st in &mut overlays.open_thread_states {
                    st.book_root_id = book_root_id.clone();
                    st.entry_id = artifact_entry_id_of(
                        &book_root_id,
                        ArtifactKind::OpenThreads,
                        &st.entry_key,
                    );
                    self.observe_timestamp(&st.updated_at);
                }
                replace_book_overlays_tx(&mut tx, &book_root_id, &overlays, OP).await?;
                rebuild_book_entry_refs_tx(&mut tx, &book_root_id, OP).await?;
            }

            save_settings_tx(&mut tx, &dump.settings, OP).await?;
            for m in &dump.ab_stats.matchups {
                self.observe_timestamp(&m.last_recorded_at);
            }
            for f in &dump.ab_stats.finding_outcomes {
                self.observe_timestamp(&f.last_recorded_at);
            }
            for s in &dump.ab_stats.suggestion_outcomes {
                self.observe_timestamp(&s.last_recorded_at);
            }
            save_ab_stats_tx(&mut tx, &dump.ab_stats, OP).await?;

            tx.commit(OP, None).await?;
            Ok(())
        })
    }
}
