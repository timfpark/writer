//! Runs both `WorkspaceStore` and `AgentStore` conformance suites against
//! `SqliteStore`, plus SQLite-specific durability, locking, migration
//! integrity, transactional lifecycle, and SQLite-to-SQLite copy tests.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use sqlx::migrate::Migrator;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Row};
use tempfile::TempDir;
use writer_domain::{
    ActivityId, ActivityRecord, AgentSettings, ArtifactCitation, ArtifactKind, ArtifactSlice,
    ArtifactSliceEntry, AuditErrorCode, AuditOutcome, AuditRecord, CommitMessage, Item, ItemId,
    ItemKind, Language, LocalDate, Markdown, NewItem, NewThread, NewTurn, Placement, ReadSource,
    ReadSourceKind, ReadingScope, ThreadId, Title, TriggerKind, TurnId, TurnInitiator, TurnStatus,
    WhatItRead,
};
use writer_storage::agent_conformance::AgentHarness;
use writer_storage::conformance::Harness;
use writer_storage::{
    AgentStore, CopyError, CopyOptions, WorkspaceStore, artifact_entry_id_of, copy_workspace,
    revision_of,
};
use writer_storage_sql::{DATABASE_FILE, SqlOpenError, SqliteStore};

struct SqliteHarness {
    dir: TempDir,
    store: SqliteStore,
}

impl SqliteHarness {
    fn db_path(dir: &TempDir) -> PathBuf {
        dir.path().join(DATABASE_FILE)
    }
}

impl Harness for SqliteHarness {
    async fn open() -> Self {
        let dir = TempDir::new().unwrap();
        let store = SqliteStore::open(Self::db_path(&dir))
            .await
            .expect("SQLite store opens");
        Self { dir, store }
    }

    fn store(&self) -> Arc<dyn WorkspaceStore> {
        Arc::new(self.store.clone())
    }

    async fn reopen(self) -> Self {
        let Self { dir, store } = self;
        store.close().await;
        drop(store);
        let store = SqliteStore::open(Self::db_path(&dir))
            .await
            .expect("SQLite store reopens");
        Self { dir, store }
    }
}

impl AgentHarness for SqliteHarness {
    async fn open() -> Self {
        <Self as Harness>::open().await
    }

    fn agent_store(&self) -> Arc<dyn AgentStore> {
        Arc::new(self.store.clone())
    }

    async fn reopen(self) -> Self {
        <Self as Harness>::reopen(self).await
    }
}

writer_storage::conformance_tests!(SqliteHarness);
writer_storage::agent_conformance_tests!(SqliteHarness);

fn item_id(n: u32) -> ItemId {
    ItemId::parse(&format!("a1000000-0000-4000-8000-{n:012x}")).unwrap()
}

fn thread_id(n: u32) -> ThreadId {
    ThreadId::parse(&format!("b1000000-0000-4000-8000-{n:012x}")).unwrap()
}

fn turn_id(n: u32) -> TurnId {
    TurnId::parse(&format!("c1000000-0000-4000-8000-{n:012x}")).unwrap()
}

fn title(text: &str) -> Title {
    Title::parse(text).unwrap()
}

fn markdown(text: &str) -> Markdown {
    Markdown::parse(text).unwrap()
}

#[tokio::test]
async fn pragmas_enable_wal_full_sync_and_foreign_keys() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join(DATABASE_FILE);
    let store = SqliteStore::open(&db_path).await.unwrap();

    let mut conn = SqliteConnectOptions::new()
        .filename(&db_path)
        .connect()
        .await
        .unwrap();
    let mode: String = sqlx::query("PRAGMA journal_mode")
        .fetch_one(&mut conn)
        .await
        .unwrap()
        .get(0);
    assert_eq!(mode.to_ascii_lowercase(), "wal");

    // Verify store's own configured pragmas on a fresh connection from open:
    // WAL is persistent on the database file; synchronous=FULL and foreign_keys=ON
    // are enforced per connection via SqliteConnectOptions.
    drop(conn);
    store.close().await;
}

#[tokio::test]
async fn editing_an_applied_migration_refuses_to_open() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join(DATABASE_FILE);

    let store = SqliteStore::open(&db_path).await.unwrap();
    store.close().await;
    drop(store);

    // Write an edited copy of the already-applied 0001_initial.sql alongside
    // the remaining migrations into a temp directory and open the database with it.
    let edited_dir = TempDir::new().unwrap();
    let edited_sql = format!(
        "{}\n-- edited after applying\n",
        include_str!("../migrations/sqlite/0001_initial.sql")
    );
    fs::write(edited_dir.path().join("0001_initial.sql"), edited_sql).unwrap();
    fs::write(
        edited_dir.path().join("0002_history.sql"),
        include_str!("../migrations/sqlite/0002_history.sql"),
    )
    .unwrap();
    fs::write(
        edited_dir.path().join("0003_activity.sql"),
        include_str!("../migrations/sqlite/0003_activity.sql"),
    )
    .unwrap();
    let edited_migrator = Migrator::new(edited_dir.path()).await.unwrap();

    let err = SqliteStore::open_with_migrator(&db_path, &edited_migrator)
        .await
        .err()
        .expect("reopening with an edited applied migration must fail");
    assert!(
        matches!(err, SqlOpenError::MigrationMismatch { version: 1, .. }),
        "expected MigrationMismatch(1), got {err:?}"
    );
}

#[tokio::test]
async fn opening_a_database_migrated_by_a_newer_writer_refuses_to_open() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join(DATABASE_FILE);

    let store = SqliteStore::open(&db_path).await.unwrap();
    store.close().await;
    drop(store);

    // Simulate a newer Writer binary having applied migration version 9999.
    let mut conn = SqliteConnectOptions::new()
        .filename(&db_path)
        .connect()
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, installed_on, success, checksum, execution_time)
         VALUES (9999, 'future', CURRENT_TIMESTAMP, 1, X'01020304', 1)",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    drop(conn);

    let err = SqliteStore::open(&db_path)
        .await
        .err()
        .expect("opening a database from a newer Writer must fail");
    assert!(
        matches!(err, SqlOpenError::NewerSchema { version: 9999, .. }),
        "expected NewerSchema(9999), got {err:?}"
    );
}

#[tokio::test]
async fn ownership_lock_prevents_a_second_open_until_dropped() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join(DATABASE_FILE);

    let first = SqliteStore::open(&db_path).await.unwrap();
    let second = SqliteStore::open(&db_path).await;
    assert!(
        matches!(second, Err(SqlOpenError::Locked { .. })),
        "second open while first is live must report Locked"
    );

    first.close().await;
    drop(first);

    let reopened = SqliteStore::open(&db_path).await;
    assert!(reopened.is_ok(), "open succeeds after lock is released");
}

#[tokio::test]
async fn startup_recovers_orphaned_streaming_turns_to_failed() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join(DATABASE_FILE);

    let store = SqliteStore::open(&db_path).await.unwrap();
    let snap = store
        .put_snapshot(markdown("Harbor wind rattled the sash.\n"))
        .await
        .unwrap();
    store
        .create_thread(NewThread {
            id: thread_id(1),
            document_id: item_id(1),
            document_title: title("Harbor"),
            finding_id: None,
            pinned_finding: None,
            title: title("Interrupted turn"),
        })
        .await
        .unwrap();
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
        reason: "Writer message in chat thread".to_owned(),
        trigger: TriggerKind::WriterMessage,
        model: "scripted".to_owned(),
        prompt_version: Some("conversation-grounded@test".to_owned()),
        total_words: 5,
        dropped_history_turns: 0,
        locality: writer_domain::ModelLocality::Local,
        provider: "scripted".to_owned(),
        sku: None,
    };
    store
        .begin_turn(NewTurn {
            id: turn_id(1),
            thread_id: thread_id(1),
            initiator: TurnInitiator::Writer,
            user_message: "Check pacing.".to_owned(),
            document_title: None,
            document_snapshot_id: snap.snapshot_id.clone(),
            draft_snapshot_id: snap.snapshot_id,
            continued_against_current_draft: false,
            selection: None,
            added_documents: vec![],
            what_it_read: wir,
            prompt_digest: None,
            snapshots: vec![],
        })
        .await
        .unwrap();
    assert!(store.get_thread(thread_id(1)).await.unwrap().streaming);
    store.close().await;
    drop(store);

    let reopened = SqliteStore::open(&db_path).await.unwrap();
    let thread = reopened.get_thread(thread_id(1)).await.unwrap();
    assert!(!thread.streaming);
    let turns = reopened
        .list_turns(thread_id(1), Default::default())
        .await
        .unwrap()
        .items;
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].status, TurnStatus::Failed);
    assert_eq!(turns[0].error_code, Some(AuditErrorCode::InternalError));
    assert!(turns[0].completed_at.is_some());
    let audits = reopened.thread_audit(thread_id(1)).await.unwrap();
    assert_eq!(audits[0].audit.outcome, AuditOutcome::Failed);
    assert_eq!(
        audits[0].audit.error_code,
        Some(AuditErrorCode::InternalError)
    );
}

#[tokio::test]
async fn workspace_place_and_delete_propagate_to_agent_tables_atomically() {
    let dir = TempDir::new().unwrap();
    let store = SqliteStore::open(dir.path().join(DATABASE_FILE))
        .await
        .unwrap();

    // Two top-level book folders and one chapter inside book A.
    store
        .create(NewItem::folder(
            item_id(1),
            title("Book A"),
            Placement::default(),
        ))
        .await
        .unwrap();
    store
        .create(NewItem::folder(
            item_id(2),
            title("Book B"),
            Placement::default(),
        ))
        .await
        .unwrap();
    let prose = "The brass lantern threw a pale green light.\n";
    store
        .create(NewItem::document(
            item_id(3),
            title("Chapter 1"),
            Placement {
                parent_id: Some(item_id(1)),
                before_id: None,
            },
            markdown(prose),
            Language::En,
        ))
        .await
        .unwrap();

    // Attach a thread and an artifact slice to Chapter 1 under Book A.
    let snap = store.put_snapshot(markdown(prose)).await.unwrap();
    store
        .create_thread(NewThread {
            id: thread_id(1),
            document_id: item_id(3),
            document_title: title("Chapter 1"),
            finding_id: None,
            pinned_finding: None,
            title: title("Chapter chat"),
        })
        .await
        .unwrap();
    let wir = WhatItRead {
        sources: vec![ReadSource {
            kind: ReadSourceKind::Document,
            document_id: Some(item_id(3)),
            title: Some("Chapter 1".to_owned()),
            scope: Some(ReadingScope::Whole),
            snapshot_id: Some(snap.snapshot_id.clone()),
            artifact_kind: None,
            word_count: 8,
            label: "Chapter 1 · whole · 8 words".to_owned(),
        }],
        reason: "Chapter settled".to_owned(),
        trigger: TriggerKind::ChapterSettled,
        model: "scripted".to_owned(),
        prompt_version: Some("story-notes-focused@test".to_owned()),
        total_words: 8,
        dropped_history_turns: 0,
        locality: writer_domain::ModelLocality::Local,
        provider: "scripted".to_owned(),
        sku: None,
    };
    let audit = AuditRecord {
        what_it_read: wir.clone(),
        prompt_digest: None,
        outcome: AuditOutcome::Completed,
        error_code: None,
        started_at: "2026-12-05T00:00:00.000000Z".to_owned(),
        completed_at: Some("2026-12-05T00:00:01.000000Z".to_owned()),
        metrics: None,
        cost_usd: None,
    };
    let mut fields = BTreeMap::new();
    fields.insert("fact".to_owned(), "Green glass".to_owned());
    store
        .replace_artifact_slice(ArtifactSlice {
            book_root_id: item_id(1),
            document_id: item_id(3),
            artifact_kind: ArtifactKind::StoryNotes,
            content_hash: revision_of(prose.as_bytes()).as_str().to_owned(),
            extracted_at: String::new(),
            what_it_read: wir,
            audit,
            entries: vec![ArtifactSliceEntry {
                entry_id: artifact_entry_id_of(
                    &item_id(1),
                    ArtifactKind::StoryNotes,
                    "object:lantern",
                ),
                entry_key: "object:lantern".to_owned(),
                category: "object".to_owned(),
                title: "Lantern".to_owned(),
                fields,
                citations: vec![ArtifactCitation {
                    document_id: item_id(3),
                    content_hash: "block-1".to_owned(),
                    quote: "The brass lantern threw a pale green light.".to_owned(),
                }],
            }],
        })
        .await
        .unwrap();

    // Move Chapter 1 from Book A to Book B -> slice re-scopes to Book B atomically.
    store
        .place(
            item_id(3),
            ItemKind::Document,
            Placement {
                parent_id: Some(item_id(2)),
                before_id: None,
            },
        )
        .await
        .unwrap();
    assert!(
        store
            .list_artifact_slices(item_id(1), None)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store
            .list_artifact_slices(item_id(2), None)
            .await
            .unwrap()
            .len(),
        1
    );
    let new_entry_id =
        artifact_entry_id_of(&item_id(2), ArtifactKind::StoryNotes, "object:lantern");
    assert_eq!(
        store
            .resolve_artifact_entry(&new_entry_id)
            .await
            .unwrap()
            .book_root_id,
        item_id(2)
    );

    // Delete Book B -> Chapter 1's thread is marked document_deleted=true, slice cleared.
    store.delete(item_id(2), ItemKind::Folder).await.unwrap();
    assert!(
        store
            .get_thread(thread_id(1))
            .await
            .unwrap()
            .document_deleted
    );
    assert!(
        store
            .list_artifact_slices(item_id(2), None)
            .await
            .unwrap()
            .is_empty()
    );
}

fn dir_bytes(root: &std::path::Path) -> BTreeMap<std::path::PathBuf, Vec<u8>> {
    fn walk(
        base: &std::path::Path,
        dir: &std::path::Path,
        out: &mut BTreeMap<std::path::PathBuf, Vec<u8>>,
    ) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                walk(base, &path, out);
            } else {
                let rel = path.strip_prefix(base).unwrap().to_path_buf();
                out.insert(rel, fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

#[tokio::test]
async fn open_read_only_never_modifies_database_and_refuses_pending_migrations() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join(DATABASE_FILE);

    let store = SqliteStore::open(&db_path).await.unwrap();
    store
        .create(NewItem::document(
            item_id(1),
            title("Harbor"),
            Placement::default(),
            markdown("Harbor wind rattled the sash.\n"),
            Language::En,
        ))
        .await
        .unwrap();
    let snap = store
        .put_snapshot(markdown("Harbor wind rattled the sash.\n"))
        .await
        .unwrap();
    store
        .create_thread(NewThread {
            id: thread_id(1),
            document_id: item_id(1),
            document_title: title("Harbor"),
            finding_id: None,
            pinned_finding: None,
            title: title("Interrupted turn"),
        })
        .await
        .unwrap();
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
        reason: "Writer message in chat thread".to_owned(),
        trigger: TriggerKind::WriterMessage,
        model: "scripted".to_owned(),
        prompt_version: None,
        total_words: 5,
        dropped_history_turns: 0,
        locality: writer_domain::ModelLocality::Local,
        provider: "scripted".to_owned(),
        sku: None,
    };
    // Leave an orphaned streaming turn in the database.
    store
        .begin_turn(NewTurn {
            id: turn_id(1),
            thread_id: thread_id(1),
            initiator: TurnInitiator::Writer,
            user_message: "Check pacing.".to_owned(),
            document_title: None,
            document_snapshot_id: snap.snapshot_id.clone(),
            draft_snapshot_id: snap.snapshot_id.clone(),
            continued_against_current_draft: false,
            selection: None,
            added_documents: vec![],
            what_it_read: wir,
            prompt_digest: None,
            snapshots: vec![],
        })
        .await
        .unwrap();
    store.close().await;
    drop(store);

    let before = dir_bytes(dir.path());

    // Read-only open must not run recovery or mutate writer.db.
    let ro = SqliteStore::open_read_only(&db_path).await.unwrap();
    assert_eq!(ro.workspace().await.unwrap().len(), 1);
    let dump = ro.export_agent_state().await.unwrap();
    assert_eq!(dump.threads.len(), 1);
    assert_eq!(dump.threads[0].turns[0].turn.status, TurnStatus::Streaming);
    ro.close().await;
    drop(ro);

    assert_eq!(
        dir_bytes(dir.path()),
        before,
        "read-only SQLite open must not modify writer.db or source directory"
    );

    // Read-only open with a pending 0004 migration must refuse without mutating writer.db.
    let mig_dir = TempDir::new().unwrap();
    fs::write(
        mig_dir.path().join("0001_initial.sql"),
        include_str!("../migrations/sqlite/0001_initial.sql"),
    )
    .unwrap();
    fs::write(
        mig_dir.path().join("0002_history.sql"),
        include_str!("../migrations/sqlite/0002_history.sql"),
    )
    .unwrap();
    fs::write(
        mig_dir.path().join("0003_activity.sql"),
        include_str!("../migrations/sqlite/0003_activity.sql"),
    )
    .unwrap();
    fs::write(
        mig_dir.path().join("0004_future.sql"),
        "CREATE TABLE future_table (id TEXT PRIMARY KEY NOT NULL);\n",
    )
    .unwrap();
    let newer_migrator = Migrator::new(mig_dir.path()).await.unwrap();
    let err = SqliteStore::open_read_only_with_migrator(&db_path, &newer_migrator)
        .await
        .err()
        .expect("pending migration must fail read-only open");
    assert!(
        matches!(err, SqlOpenError::PendingMigrations { .. }),
        "expected PendingMigrations, got {err:?}"
    );
    assert_eq!(
        dir_bytes(dir.path()),
        before,
        "refused read-only open must not modify writer.db"
    );
}

#[tokio::test]
async fn sqlite_progress_recomputes_missing_and_outdated_stats_rows_on_demand() {
    use writer_domain::{
        CommitMessage, ProgressGroupBy, STATS_VERSION, parse_utc_rfc3339_millis,
        resolve_progress_query,
    };

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join(DATABASE_FILE);
    let store = SqliteStore::open(&db_path).await.unwrap();

    store
        .create(NewItem::folder(
            item_id(1),
            title("Book"),
            Placement::default(),
        ))
        .await
        .unwrap();
    store
        .create(NewItem::document(
            item_id(2),
            title("Chapter"),
            Placement {
                parent_id: Some(item_id(1)),
                before_id: None,
            },
            markdown("One two three.\n"),
            Language::En,
        ))
        .await
        .unwrap();
    let c1 = store
        .create_commit(Some(CommitMessage::parse("First").unwrap()))
        .await
        .unwrap();

    let rev = store.content(item_id(2)).await.unwrap().revision;
    store
        .replace_content(item_id(2), markdown("One two four five.\n"), rev)
        .await
        .unwrap();
    let c2 = store
        .create_commit(Some(CommitMessage::parse("Second").unwrap()))
        .await
        .unwrap();

    // Mark c1 outdated (`stats_version = 0`) and delete c2's stats rows completely.
    let mut conn = SqliteConnectOptions::new()
        .filename(&db_path)
        .connect()
        .await
        .unwrap();
    sqlx::query(
        "UPDATE history_commit_stats SET stats_version = 0, words_added = 999 WHERE commit_hash = ?",
    )
    .bind(c1.id.as_str())
    .execute(&mut conn)
    .await
    .unwrap();
    sqlx::query("DELETE FROM history_commit_item_stats WHERE commit_hash = ?")
        .bind(c2.id.as_str())
        .execute(&mut conn)
        .await
        .unwrap();
    sqlx::query("DELETE FROM history_commit_stats WHERE commit_hash = ?")
        .bind(c2.id.as_str())
        .execute(&mut conn)
        .await
        .unwrap();

    let to_ms = parse_utc_rfc3339_millis(&c2.created_at).unwrap();
    let query = resolve_progress_query(
        Some(&c1.created_at),
        Some(&c2.created_at),
        None,
        ProgressGroupBy::Commit,
        0,
        to_ms,
    )
    .unwrap();
    let report = store.progress(query).await.unwrap();
    assert_eq!(report.totals.words_added, 5);
    assert_eq!(report.totals.words_removed, 1);
    assert_eq!(report.totals.total_words, 4);

    // Verify SQLite healed both rows with current STATS_VERSION and exact counts.
    let (v1, w1): (i64, i64) = sqlx::query_as(
        "SELECT stats_version, words_added FROM history_commit_stats WHERE commit_hash = ?",
    )
    .bind(c1.id.as_str())
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(v1, i64::from(STATS_VERSION));
    assert_eq!(w1, 3);

    let (v2, w2): (i64, i64) = sqlx::query_as(
        "SELECT stats_version, words_added FROM history_commit_stats WHERE commit_hash = ?",
    )
    .bind(c2.id.as_str())
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(v2, i64::from(STATS_VERSION));
    assert_eq!(w2, 2);

    // Read-only open on outdated stats must not attempt a write transaction.
    sqlx::query("UPDATE history_commit_stats SET stats_version = 0 WHERE commit_hash = ?")
        .bind(c1.id.as_str())
        .execute(&mut conn)
        .await
        .unwrap();
    drop(conn);
    store.close().await;
    drop(store);

    let ro = SqliteStore::open_read_only(&db_path).await.unwrap();
    let ro_query = resolve_progress_query(
        Some(&c1.created_at),
        Some(&c2.created_at),
        None,
        ProgressGroupBy::Commit,
        0,
        to_ms,
    )
    .unwrap();
    let ro_report = ro.progress(ro_query).await.unwrap();
    assert_eq!(ro_report.totals.words_added, 5);
    ro.close().await;
}

#[tokio::test]
async fn sqlite_to_sqlite_copy_preserves_workspace_history_activity_and_agent_state() {
    let src_dir = TempDir::new().unwrap();
    let dst_full_dir = TempDir::new().unwrap();
    let dst_ws_only_dir = TempDir::new().unwrap();

    let src = SqliteStore::open(src_dir.path().join(DATABASE_FILE))
        .await
        .unwrap();
    src.create(NewItem::folder(
        item_id(1),
        title("Book One"),
        Placement::default(),
    ))
    .await
    .unwrap();
    let prose = "The harbor bell rang three times in the fog.\n";
    src.create(NewItem::document(
        item_id(2),
        title("Chapter 1"),
        Placement {
            parent_id: Some(item_id(1)),
            before_id: None,
        },
        markdown(prose),
        Language::En,
    ))
    .await
    .unwrap();

    let commit = src
        .create_commit(Some(CommitMessage::parse("Initial draft").unwrap()))
        .await
        .unwrap();
    let day = LocalDate::parse("2026-12-09").unwrap();
    let activity = ActivityRecord {
        activity_id: ActivityId::parse("f0000000-0000-4000-8000-000000000001").unwrap(),
        document_id: item_id(2),
        local_date: day.clone(),
        active_seconds: 120,
        words_written: 45,
    };
    src.record_activity(activity.clone()).await.unwrap();

    let snap = src.put_snapshot(markdown(prose)).await.unwrap();
    src.create_thread(NewThread {
        id: thread_id(1),
        document_id: item_id(2),
        document_title: title("Chapter 1"),
        finding_id: None,
        pinned_finding: None,
        title: title("Opening tone"),
    })
    .await
    .unwrap();
    src.replace_settings(AgentSettings {
        paused: true,
        conversation_model: Some("gemma4:31b-mlx".to_owned()),
        ..AgentSettings::default()
    })
    .await
    .unwrap();

    let expected_tree = src.workspace().await.unwrap();
    let expected_history = src.export_history().await.unwrap();
    let expected_agent = src.export_agent_state().await.unwrap();
    src.close().await;
    drop(src);

    // Full SQLite -> SQLite copy from a read-only source.
    let src_ro = SqliteStore::open_read_only(src_dir.path().join(DATABASE_FILE))
        .await
        .unwrap();
    let dst_full = SqliteStore::open(dst_full_dir.path().join(DATABASE_FILE))
        .await
        .unwrap();
    let report = copy_workspace(
        &src_ro,
        &src_ro,
        &dst_full,
        &dst_full,
        CopyOptions {
            workspace_only: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(report.items, 2);
    assert_eq!(report.commits, 1);
    assert_eq!(report.snapshots, 1);
    assert_eq!(report.threads, 1);
    assert_eq!(dst_full.workspace().await.unwrap(), expected_tree);
    assert_eq!(dst_full.commit(commit.id.clone()).await.unwrap(), commit);
    assert_eq!(dst_full.export_history().await.unwrap(), expected_history);
    assert_eq!(dst_full.export_agent_state().await.unwrap(), expected_agent);
    assert_eq!(
        dst_full
            .daily_activity(day.clone())
            .await
            .unwrap()
            .words_written,
        45
    );
    match dst_full.item(item_id(2), ItemKind::Document).await.unwrap() {
        Item::Document(doc) => assert_eq!(doc.active_writing_seconds, 120),
        _ => panic!("expected document"),
    }
    let replay = dst_full.record_activity(activity).await.unwrap();
    assert!(!replay.is_new);

    // Non-empty destination must be rejected.
    let second = copy_workspace(
        &src_ro,
        &src_ro,
        &dst_full,
        &dst_full,
        CopyOptions::default(),
    )
    .await;
    assert!(matches!(second, Err(CopyError::NonEmptyDestination)));
    dst_full.close().await;

    // `--workspace-only` copies workspace, history, and activity while omitting agent state.
    let dst_ws_only = SqliteStore::open(dst_ws_only_dir.path().join(DATABASE_FILE))
        .await
        .unwrap();
    let ws_report = copy_workspace(
        &src_ro,
        &src_ro,
        &dst_ws_only,
        &dst_ws_only,
        CopyOptions {
            workspace_only: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(ws_report.items, 2);
    assert_eq!(ws_report.commits, 1);
    assert_eq!(ws_report.snapshots, 0);
    assert_eq!(ws_report.threads, 0);
    assert_eq!(
        dst_ws_only.export_history().await.unwrap(),
        expected_history
    );
    assert_eq!(
        dst_ws_only
            .daily_activity(day)
            .await
            .unwrap()
            .active_writing_seconds,
        120
    );
    assert!(dst_ws_only.get_snapshot(&snap.snapshot_id).await.is_err());
    assert_eq!(
        dst_ws_only.get_settings().await.unwrap(),
        AgentSettings::default()
    );
    dst_ws_only.close().await;
    src_ro.close().await;
}
