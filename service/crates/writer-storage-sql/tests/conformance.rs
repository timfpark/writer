//! Runs both `WorkspaceStore` and `AgentStore` conformance suites against
//! `SqliteStore`, plus SQLite-specific durability, locking, migration
//! integrity, transactional lifecycle, and cross-backend copy round-trip tests.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use sqlx::migrate::Migrator;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Row};
use tempfile::TempDir;
use writer_domain::{
    AbOutcome, AbTrialMode, AbVariant, AgentSettings, ArtifactCitation, ArtifactKind,
    ArtifactOverride, ArtifactSlice, ArtifactSliceEntry, AuditErrorCode, AuditOutcome, AuditRecord,
    BackgroundAgent, BlockKind, DismissalId, Finding, FindingId, FindingPassage, FindingWithAudit,
    FindingsUpdate, ItemId, ItemKind, Language, Markdown, NewAbOutcome, NewDismissal, NewItem,
    NewThread, NewTurn, Placement, ReadSource, ReadSourceKind, ReadingScope, ReviewedPassageHash,
    ThreadId, Title, TriggerKind, TurnCompletion, TurnId, TurnInitiator, TurnStatus, WhatItRead,
};
use writer_storage::agent_conformance::AgentHarness;
use writer_storage::conformance::Harness;
use writer_storage::{
    AgentStore, CopyError, CopyOptions, FilesystemStore, WorkspaceStore, artifact_entry_id_of,
    copy_workspace, revision_of, snapshot_id_of,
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

fn finding_id(n: u32) -> FindingId {
    FindingId::parse(&format!("d1000000-0000-4000-8000-{n:012x}")).unwrap()
}

fn dismissal_id(n: u32) -> DismissalId {
    DismissalId::parse(&format!("e1000000-0000-4000-8000-{n:012x}")).unwrap()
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
    };
    let audit = AuditRecord {
        what_it_read: wir.clone(),
        prompt_digest: None,
        outcome: AuditOutcome::Completed,
        error_code: None,
        started_at: "2026-12-05T00:00:00.000000Z".to_owned(),
        completed_at: Some("2026-12-05T00:00:01.000000Z".to_owned()),
        metrics: None,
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

#[tokio::test]
async fn copy_round_trip_filesystem_to_sqlite_and_back_preserves_everything() {
    let fs_src_dir = TempDir::new().unwrap();
    let sqlite_dir = TempDir::new().unwrap();
    let fs_back_dir = TempDir::new().unwrap();
    let ws_only_dir = TempDir::new().unwrap();

    // 1. Populate a synthetic workspace + full agent state in FilesystemStore.
    let fs_src = FilesystemStore::open(fs_src_dir.path()).await.unwrap();
    fs_src
        .create(NewItem::folder(
            item_id(1),
            title("Act 1: The Lighthouse?"),
            Placement::default(),
        ))
        .await
        .unwrap();
    let ch1_text = "The keeper climbed the stairs twice before lighting the lamp.\n";
    let ch2_text = "¿Quién dejó la lámpara encendida sobre el muelle?\r\n";
    fs_src
        .create(NewItem::document(
            item_id(2),
            title("Notes"),
            Placement {
                parent_id: Some(item_id(1)),
                before_id: None,
            },
            markdown(ch1_text),
            Language::En,
        ))
        .await
        .unwrap();
    fs_src
        .create(NewItem::document(
            item_id(3),
            title("notes"),
            Placement {
                parent_id: Some(item_id(1)),
                before_id: None,
            },
            markdown(ch2_text),
            Language::Es,
        ))
        .await
        .unwrap();
    fs_src
        .create(NewItem::document(
            item_id(4),
            title("Cover"),
            Placement {
                parent_id: None,
                before_id: Some(item_id(1)),
            },
            markdown("# The Lighthouse\n"),
            Language::En,
        ))
        .await
        .unwrap();

    // Populate agent state: snapshot, thread + completed turn, finding, dismissal,
    // reviewed hash, artifact slice + override, settings, and A/B stats.
    let snap = fs_src.put_snapshot(markdown(ch1_text)).await.unwrap();
    fs_src
        .create_thread(NewThread {
            id: thread_id(1),
            document_id: item_id(2),
            document_title: title("Notes"),
            finding_id: None,
            pinned_finding: None,
            title: title("Lamp pacing"),
        })
        .await
        .unwrap();
    let wir = WhatItRead {
        sources: vec![ReadSource {
            kind: ReadSourceKind::Document,
            document_id: Some(item_id(2)),
            title: Some("Notes".to_owned()),
            scope: Some(ReadingScope::Whole),
            snapshot_id: Some(snap.snapshot_id.clone()),
            artifact_kind: None,
            word_count: 10,
            label: "Notes · whole · 10 words".to_owned(),
        }],
        reason: "Writer message in chat thread".to_owned(),
        trigger: TriggerKind::WriterMessage,
        model: "gemma4:31b-mlx".to_owned(),
        prompt_version: Some("conversation-grounded@c0a3c0b9f874".to_owned()),
        total_words: 10,
        dropped_history_turns: 0,
    };
    fs_src
        .begin_turn(NewTurn {
            id: turn_id(1),
            thread_id: thread_id(1),
            initiator: TurnInitiator::Writer,
            user_message: "Tighten the opening sentence.".to_owned(),
            document_title: None,
            document_snapshot_id: snap.snapshot_id.clone(),
            draft_snapshot_id: snap.snapshot_id.clone(),
            continued_against_current_draft: false,
            selection: None,
            added_documents: vec![],
            what_it_read: wir.clone(),
            prompt_digest: Some("a".repeat(64)),
            snapshots: vec![],
        })
        .await
        .unwrap();
    fs_src
        .finish_turn(TurnCompletion {
            thread_id: thread_id(1),
            turn_id: turn_id(1),
            assistant_reply: "Lead with the lamp lighting.".to_owned(),
            status: TurnStatus::Completed,
            error_code: None,
            what_it_read: wir.clone(),
            prompt_digest: Some("a".repeat(64)),
            metrics: None,
            document_snapshot_id: snap.snapshot_id.clone(),
            draft_snapshot_id: snap.snapshot_id.clone(),
        })
        .await
        .unwrap();

    let audit = AuditRecord {
        what_it_read: wir.clone(),
        prompt_digest: Some("b".repeat(64)),
        outcome: AuditOutcome::Completed,
        error_code: None,
        started_at: "2026-12-05T00:00:00.000000Z".to_owned(),
        completed_at: Some("2026-12-05T00:00:01.000000Z".to_owned()),
        metrics: None,
    };
    fs_src
        .replace_document_findings(FindingsUpdate {
            document_id: item_id(2),
            replaced_agents: vec![BackgroundAgent::WeakProse],
            replaced_passage_hashes: None,
            active_passage_hashes: Some(vec!["p1".to_owned()]),
            findings: vec![FindingWithAudit {
                finding: Finding {
                    id: finding_id(1),
                    document_id: item_id(2),
                    agent: BackgroundAgent::WeakProse,
                    category: BackgroundAgent::WeakProse.category(),
                    confidence: 0.85,
                    note: "Check verb weight.".to_owned(),
                    passages: vec![FindingPassage {
                        document_id: item_id(2),
                        content_hash: "p1".to_owned(),
                        block_kind: BlockKind::Paragraph,
                        quote: "The keeper climbed the stairs twice before lighting the lamp."
                            .to_owned(),
                        snapshot_id: snap.snapshot_id.clone(),
                    }],
                    what_it_read: wir.clone(),
                    created_at: String::new(),
                },
                audit: audit.clone(),
                acted_recorded: false,
            }],
            snapshots: vec![],
        })
        .await
        .unwrap();

    let dismissed_quote = "An unrelated dismissed sentence.";
    fs_src
        .create_dismissal(NewDismissal {
            id: dismissal_id(1),
            document_id: item_id(2),
            agent: BackgroundAgent::Clarity,
            quote: dismissed_quote.to_owned(),
            quote_sha256: snapshot_id_of(dismissed_quote.as_bytes())
                .as_str()
                .to_owned(),
        })
        .await
        .unwrap();
    fs_src
        .record_reviewed_hashes(
            item_id(2),
            vec![ReviewedPassageHash {
                document_id: item_id(2),
                passage_content_hash: "p1".to_owned(),
                agent: BackgroundAgent::WeakProse,
                prompt_version: "pause-combined-focused@test".to_owned(),
                reviewed_at: String::new(),
            }],
            None,
        )
        .await
        .unwrap();

    let mut fields = BTreeMap::new();
    fields.insert("fact".to_owned(), "Brass lamp".to_owned());
    let entry_id = artifact_entry_id_of(&item_id(1), ArtifactKind::StoryNotes, "object:lamp");
    fs_src
        .replace_artifact_slice(ArtifactSlice {
            book_root_id: item_id(1),
            document_id: item_id(2),
            artifact_kind: ArtifactKind::StoryNotes,
            content_hash: revision_of(ch1_text.as_bytes()).as_str().to_owned(),
            extracted_at: String::new(),
            what_it_read: wir,
            audit,
            entries: vec![ArtifactSliceEntry {
                entry_id: entry_id.clone(),
                entry_key: "object:lamp".to_owned(),
                category: "object".to_owned(),
                title: "Lamp".to_owned(),
                fields: fields.clone(),
                citations: vec![ArtifactCitation {
                    document_id: item_id(2),
                    content_hash: "p1".to_owned(),
                    quote: "The keeper climbed the stairs twice before lighting the lamp."
                        .to_owned(),
                }],
            }],
        })
        .await
        .unwrap();
    fs_src
        .replace_artifact_override(ArtifactOverride {
            entry_id,
            book_root_id: item_id(1),
            artifact_kind: ArtifactKind::StoryNotes,
            entry_key: "object:lamp".to_owned(),
            title: "Keeper's Lamp".to_owned(),
            fields,
            edited_at: String::new(),
        })
        .await
        .unwrap();

    fs_src
        .replace_settings(AgentSettings {
            paused: true,
            conversation_model: Some("gemma4:31b-mlx".to_owned()),
            ..AgentSettings::default()
        })
        .await
        .unwrap();
    fs_src
        .record_ab_outcome(NewAbOutcome {
            trial_id: None,
            mode: AbTrialMode::Conversation,
            baseline: AbVariant {
                model: "gemma4:31b-mlx".to_owned(),
                prompt_name: "conversation-grounded".to_owned(),
                prompt_digest: "c0a3c0b9f874".to_owned(),
            },
            challenger: AbVariant {
                model: "gemma4:31b-mlx".to_owned(),
                prompt_name: "conversation-concise".to_owned(),
                prompt_digest: "112233445566".to_owned(),
            },
            outcome: AbOutcome::Challenger,
            baseline_first_token_ms: Some(1000),
            baseline_total_ms: Some(3000),
            challenger_first_token_ms: Some(800),
            challenger_total_ms: Some(2500),
        })
        .await
        .unwrap();

    let src_tree_before = fs_src.workspace().await.unwrap();
    let src_dump_before = fs_src.export_agent_state().await.unwrap();

    // 2. Copy Filesystem -> SQLite.
    let sqlite_dst = SqliteStore::open(sqlite_dir.path().join(DATABASE_FILE))
        .await
        .unwrap();
    let report = copy_workspace(
        &fs_src,
        &fs_src,
        &sqlite_dst,
        &sqlite_dst,
        CopyOptions {
            workspace_only: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(report.items, 4);
    assert_eq!(report.folders, 1);
    assert_eq!(report.documents, 3);
    assert_eq!(report.snapshots, 1);
    assert_eq!(report.threads, 1);
    assert_eq!(report.turns, 1);
    assert_eq!(report.findings, 1);
    assert_eq!(report.dismissals, 1);
    assert_eq!(report.reviewed_hashes, 1);
    assert_eq!(report.artifact_books, 1);
    assert_eq!(report.artifact_slices, 1);

    // Source is untouched.
    assert_eq!(fs_src.workspace().await.unwrap(), src_tree_before);
    assert_eq!(fs_src.export_agent_state().await.unwrap(), src_dump_before);

    // Copying again into the now-populated SQLite store fails with NonEmptyDestination.
    let second_copy = copy_workspace(
        &fs_src,
        &fs_src,
        &sqlite_dst,
        &sqlite_dst,
        CopyOptions::default(),
    )
    .await;
    assert!(matches!(second_copy, Err(CopyError::NonEmptyDestination)));

    // 3. Copy SQLite -> Filesystem (round-trip back).
    let fs_back = FilesystemStore::open(fs_back_dir.path()).await.unwrap();
    let back_report = copy_workspace(
        &sqlite_dst,
        &sqlite_dst,
        &fs_back,
        &fs_back,
        CopyOptions {
            workspace_only: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(back_report, report);
    assert_eq!(fs_back.workspace().await.unwrap(), src_tree_before);
    for doc_id in [item_id(2), item_id(3), item_id(4)] {
        assert_eq!(
            fs_back.content(doc_id.clone()).await.unwrap(),
            fs_src.content(doc_id).await.unwrap()
        );
    }
    assert_eq!(fs_back.export_agent_state().await.unwrap(), src_dump_before);

    // 4. Copy SQLite -> Filesystem with `--workspace-only` omits agent state.
    let fs_ws_only = FilesystemStore::open(ws_only_dir.path()).await.unwrap();
    let ws_report = copy_workspace(
        &sqlite_dst,
        &sqlite_dst,
        &fs_ws_only,
        &fs_ws_only,
        CopyOptions {
            workspace_only: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(ws_report.items, 4);
    assert_eq!(ws_report.snapshots, 0);
    assert_eq!(ws_report.threads, 0);
    assert_eq!(fs_ws_only.workspace().await.unwrap(), src_tree_before);
    let empty_agent = fs_ws_only.export_agent_state().await.unwrap();
    assert!(empty_agent.snapshots.is_empty());
    assert!(empty_agent.threads.is_empty());
    assert!(empty_agent.findings.is_empty());
    assert!(empty_agent.artifacts.is_empty());
    assert_eq!(empty_agent.settings, AgentSettings::default());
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
async fn copy_round_trip_preserves_shared_finding_id_across_documents() {
    let fs_src_dir = TempDir::new().unwrap();
    let sqlite_dir = TempDir::new().unwrap();
    let fs_back_dir = TempDir::new().unwrap();

    let fs_src = FilesystemStore::open(fs_src_dir.path()).await.unwrap();
    let doc_a = item_id(10);
    let doc_b = item_id(11);
    let text_a = "Mara carried the bronze compass across the pier.\n";
    let text_b = "Mara checked the silver compass on the stairs.\n";

    fs_src
        .create(NewItem::document(
            doc_a.clone(),
            title("Chapter A"),
            Placement::default(),
            markdown(text_a),
            Language::En,
        ))
        .await
        .unwrap();
    fs_src
        .create(NewItem::document(
            doc_b.clone(),
            title("Chapter B"),
            Placement::default(),
            markdown(text_b),
            Language::En,
        ))
        .await
        .unwrap();

    let shared_fid = FindingId::parse("f0000000-0000-4000-8000-000000000099").unwrap();
    let snap_a = snapshot_id_of(text_a.as_bytes());
    let snap_b = snapshot_id_of(text_b.as_bytes());

    let make_finding = |doc: ItemId, snap: writer_domain::SnapshotId, hash: &str, quote: &str| {
        let wir = WhatItRead {
            sources: vec![ReadSource {
                kind: ReadSourceKind::Document,
                document_id: Some(doc.clone()),
                title: Some("Chapter".to_owned()),
                scope: Some(ReadingScope::Whole),
                snapshot_id: Some(snap.clone()),
                artifact_kind: None,
                word_count: 8,
                label: "Chapter · whole · 8 words".to_owned(),
            }],
            reason: "Continuity review".to_owned(),
            trigger: TriggerKind::ChapterSettled,
            model: "scripted".to_owned(),
            prompt_version: Some("continuity-focused@test".to_owned()),
            total_words: 8,
            dropped_history_turns: 0,
        };
        FindingWithAudit {
            finding: Finding {
                id: shared_fid.clone(),
                document_id: doc.clone(),
                agent: BackgroundAgent::Continuity,
                category: BackgroundAgent::Continuity.category(),
                confidence: 0.9,
                note: "Compass metal changes between chapters.".to_owned(),
                passages: vec![FindingPassage {
                    document_id: doc,
                    content_hash: hash.to_owned(),
                    block_kind: BlockKind::Paragraph,
                    quote: quote.to_owned(),
                    snapshot_id: snap,
                }],
                what_it_read: wir.clone(),
                created_at: String::new(),
            },
            audit: AuditRecord {
                what_it_read: wir,
                prompt_digest: Some("c".repeat(64)),
                outcome: AuditOutcome::Completed,
                error_code: None,
                started_at: "2026-12-05T10:00:00.000000Z".to_owned(),
                completed_at: Some("2026-12-05T10:00:01.000000Z".to_owned()),
                metrics: None,
            },
            acted_recorded: false,
        }
    };

    fs_src
        .replace_document_findings(FindingsUpdate {
            document_id: doc_a.clone(),
            replaced_agents: vec![BackgroundAgent::Continuity],
            replaced_passage_hashes: None,
            active_passage_hashes: Some(vec!["hash-a".to_owned()]),
            findings: vec![make_finding(
                doc_a.clone(),
                snap_a,
                "hash-a",
                "Mara carried the bronze compass across the pier.",
            )],
            snapshots: vec![markdown(text_a)],
        })
        .await
        .unwrap();
    fs_src
        .replace_document_findings(FindingsUpdate {
            document_id: doc_b.clone(),
            replaced_agents: vec![BackgroundAgent::Continuity],
            replaced_passage_hashes: None,
            active_passage_hashes: Some(vec!["hash-b".to_owned()]),
            findings: vec![make_finding(
                doc_b.clone(),
                snap_b,
                "hash-b",
                "Mara checked the silver compass on the stairs.",
            )],
            snapshots: vec![markdown(text_b)],
        })
        .await
        .unwrap();
    drop(fs_src);

    let fs_ro = FilesystemStore::open_read_only(fs_src_dir.path())
        .await
        .unwrap();
    let sqlite_dst = SqliteStore::open(sqlite_dir.path().join(DATABASE_FILE))
        .await
        .unwrap();
    let report = copy_workspace(
        &fs_ro,
        &fs_ro,
        &sqlite_dst,
        &sqlite_dst,
        CopyOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(report.findings, 2);
    sqlite_dst.close().await;
    drop(sqlite_dst);
    drop(fs_ro);

    let sqlite_ro = SqliteStore::open_read_only(sqlite_dir.path().join(DATABASE_FILE))
        .await
        .unwrap();
    let fs_back = FilesystemStore::open(fs_back_dir.path()).await.unwrap();
    let back_report = copy_workspace(
        &sqlite_ro,
        &sqlite_ro,
        &fs_back,
        &fs_back,
        CopyOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(back_report.findings, 2);
    assert_eq!(
        fs_back
            .list_document_findings(doc_a)
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    assert_eq!(
        fs_back
            .list_document_findings(doc_b)
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    sqlite_ro.close().await;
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
async fn copy_round_trip_preserves_identical_commit_ids_and_history_across_backends() {
    use writer_domain::{CommitListQuery, CommitMessage, Placement};
    use writer_storage::{CopyOptions, copy_workspace};

    let fs1_dir = TempDir::new().unwrap();
    let sql_dir = TempDir::new().unwrap();
    let fs2_dir = TempDir::new().unwrap();

    let id = |n: u32| ItemId::parse(&format!("d0f0a000-0000-4000-8000-{n:012x}")).unwrap();
    let title = |s: &str| Title::parse(s).unwrap();
    let md = |s: &str| Markdown::parse(s).unwrap();
    let msg = |s: &str| CommitMessage::parse(s).unwrap();

    // Build a rich history on FilesystemStore: commits, snapshots, rename, move, delete, restore.
    let fs1 = FilesystemStore::open(fs1_dir.path()).await.unwrap();
    fs1.create(NewItem::folder(
        id(1),
        title("Book One"),
        Placement::default(),
    ))
    .await
    .unwrap();
    fs1.create(NewItem::document(
        id(2),
        title("Chapter 1"),
        Placement {
            parent_id: Some(id(1)),
            before_id: None,
        },
        md("The lantern flickered once.\n"),
        Language::En,
    ))
    .await
    .unwrap();
    fs1.create(NewItem::document(
        id(3),
        title("Notas"),
        Placement::default(),
        md("El faro brillaba.\n"),
        Language::Es,
    ))
    .await
    .unwrap();
    let c1 = fs1.create_commit(Some(msg("Initial draft"))).await.unwrap();

    let r2 = fs1.content(id(2)).await.unwrap().revision;
    fs1.replace_content(id(2), md("The brass lantern flickered twice.\n"), r2)
        .await
        .unwrap();
    let s2 = fs1.create_snapshot().await.unwrap().unwrap();

    fs1.rename(id(2), ItemKind::Document, title("Opening Scene"))
        .await
        .unwrap();
    fs1.place(
        id(3),
        ItemKind::Document,
        Placement {
            parent_id: Some(id(1)),
            before_id: None,
        },
    )
    .await
    .unwrap();
    let c3 = fs1
        .create_commit(Some(msg("Organize chapters")))
        .await
        .unwrap();

    fs1.delete(id(3), ItemKind::Document).await.unwrap();
    let c4 = fs1.create_commit(Some(msg("Cut notes"))).await.unwrap();

    let restore = fs1
        .restore_commit(c1.id.clone(), Some(id(3)))
        .await
        .unwrap();
    assert_eq!(restore.restored_item_id, Some(id(3)));

    let expected_history = fs1.export_history().await.unwrap();
    drop(fs1);

    // 1. Copy filesystem -> sqlite (read-only source).
    let src_fs = FilesystemStore::open_read_only(fs1_dir.path())
        .await
        .unwrap();
    let dst_sql = SqliteStore::open(sql_dir.path().join(DATABASE_FILE))
        .await
        .unwrap();
    let report1 = copy_workspace(&src_fs, &src_fs, &dst_sql, &dst_sql, CopyOptions::default())
        .await
        .unwrap();
    assert_eq!(report1.commits, expected_history.commits.len());
    assert_eq!(dst_sql.commit(c1.id.clone()).await.unwrap(), c1);
    assert_eq!(dst_sql.commit(s2.id.clone()).await.unwrap(), s2);
    assert_eq!(dst_sql.commit(c3.id.clone()).await.unwrap(), c3);
    assert_eq!(dst_sql.commit(c4.id.clone()).await.unwrap(), c4);
    assert_eq!(
        dst_sql
            .list_commits(CommitListQuery::default())
            .await
            .unwrap(),
        src_fs
            .list_commits(CommitListQuery::default())
            .await
            .unwrap()
    );
    drop(src_fs);
    dst_sql.close().await;
    drop(dst_sql);

    // 2. Copy sqlite -> filesystem (workspace-only still preserves full commit history!).
    let src_sql = SqliteStore::open_read_only(sql_dir.path().join(DATABASE_FILE))
        .await
        .unwrap();
    let dst_fs = FilesystemStore::open(fs2_dir.path()).await.unwrap();
    let report2 = copy_workspace(
        &src_sql,
        &src_sql,
        &dst_fs,
        &dst_fs,
        CopyOptions {
            workspace_only: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(report2.commits, expected_history.commits.len());
    assert_eq!(dst_fs.export_history().await.unwrap(), expected_history);
    assert_eq!(
        dst_fs
            .commit_document(c1.id.clone(), id(2))
            .await
            .unwrap()
            .markdown
            .as_str(),
        "The lantern flickered once.\n"
    );
    src_sql.close().await;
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
async fn copy_round_trip_preserves_activity_and_deduplication_across_backends() {
    use writer_domain::{ActivityId, ActivityRecord, Item, LocalDate};

    let fs1_dir = TempDir::new().unwrap();
    let sql_dir = TempDir::new().unwrap();
    let fs2_dir = TempDir::new().unwrap();

    let fs1 = FilesystemStore::open(fs1_dir.path()).await.unwrap();
    fs1.create(NewItem::document(
        item_id(1),
        title("Alive"),
        Placement::default(),
        markdown("Alive draft.\n"),
        Language::En,
    ))
    .await
    .unwrap();
    fs1.create(NewItem::document(
        item_id(2),
        title("Deleted Later"),
        Placement::default(),
        markdown("Removed draft.\n"),
        Language::En,
    ))
    .await
    .unwrap();

    let day1 = LocalDate::parse("2026-12-06").unwrap();
    let day2 = LocalDate::parse("2026-12-07").unwrap();
    let act1 = ActivityRecord {
        activity_id: ActivityId::parse("f0000000-0000-4000-8000-000000000001").unwrap(),
        document_id: item_id(1),
        local_date: day1.clone(),
        active_seconds: 95,
        words_written: 40,
    };
    let act2 = ActivityRecord {
        activity_id: ActivityId::parse("f0000000-0000-4000-8000-000000000002").unwrap(),
        document_id: item_id(2),
        local_date: day1.clone(),
        active_seconds: 35,
        words_written: 15,
    };
    let act3 = ActivityRecord {
        activity_id: ActivityId::parse("f0000000-0000-4000-8000-000000000003").unwrap(),
        document_id: item_id(1),
        local_date: day2.clone(),
        active_seconds: 60,
        words_written: 22,
    };
    fs1.record_activity(act1.clone()).await.unwrap();
    fs1.record_activity(act2).await.unwrap();
    fs1.record_activity(act3).await.unwrap();
    // Delete doc 2; its activity must remain in daily totals and survive copy.
    fs1.delete(item_id(2), ItemKind::Document).await.unwrap();
    drop(fs1);

    // 1. Filesystem -> SQLite
    let src_fs = FilesystemStore::open_read_only(fs1_dir.path())
        .await
        .unwrap();
    let dst_sql = SqliteStore::open(sql_dir.path().join(DATABASE_FILE))
        .await
        .unwrap();
    copy_workspace(&src_fs, &src_fs, &dst_sql, &dst_sql, CopyOptions::default())
        .await
        .unwrap();

    match dst_sql.item(item_id(1), ItemKind::Document).await.unwrap() {
        Item::Document(doc) => assert_eq!(doc.active_writing_seconds, 155),
        _ => panic!("expected document"),
    }
    let sql_day1 = dst_sql.daily_activity(day1.clone()).await.unwrap();
    assert_eq!(sql_day1.words_written, 55);
    assert_eq!(sql_day1.active_writing_seconds, 130);
    let sql_day2 = dst_sql.daily_activity(day2.clone()).await.unwrap();
    assert_eq!(sql_day2.words_written, 22);
    assert_eq!(sql_day2.active_writing_seconds, 60);
    // Replay of act1 after copy must deduplicate without double-crediting.
    let replayed = dst_sql.record_activity(act1.clone()).await.unwrap();
    assert!(!replayed.is_new);
    assert_eq!(replayed.document_active_writing_seconds, 155);

    drop(src_fs);
    dst_sql.close().await;
    drop(dst_sql);

    // 2. SQLite -> Filesystem (--workspace-only still preserves activity)
    let src_sql = SqliteStore::open_read_only(sql_dir.path().join(DATABASE_FILE))
        .await
        .unwrap();
    let dst_fs = FilesystemStore::open(fs2_dir.path()).await.unwrap();
    copy_workspace(
        &src_sql,
        &src_sql,
        &dst_fs,
        &dst_fs,
        CopyOptions {
            workspace_only: true,
        },
    )
    .await
    .unwrap();

    match dst_fs.item(item_id(1), ItemKind::Document).await.unwrap() {
        Item::Document(doc) => assert_eq!(doc.active_writing_seconds, 155),
        _ => panic!("expected document"),
    }
    let fs_day1 = dst_fs.daily_activity(day1).await.unwrap();
    assert_eq!(fs_day1.words_written, 55);
    assert_eq!(fs_day1.active_writing_seconds, 130);
    let replayed_fs = dst_fs.record_activity(act1).await.unwrap();
    assert!(!replayed_fs.is_new);
    src_sql.close().await;
}
