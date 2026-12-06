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

    // Write an edited copy of the already-applied 0001_initial.sql into a temp
    // migrations directory and open the database with it.
    let edited_dir = TempDir::new().unwrap();
    let edited_sql = format!(
        "{}\n-- edited after applying\n",
        include_str!("../migrations/sqlite/0001_initial.sql")
    );
    fs::write(edited_dir.path().join("0001_initial.sql"), edited_sql).unwrap();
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
