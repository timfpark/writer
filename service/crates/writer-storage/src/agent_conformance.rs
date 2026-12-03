//! The ADR 0014 `AgentStore` conformance suite every backend passes.
//!
//! A backend's test target enables the `conformance` feature, implements
//! [`AgentHarness`], and expands every case with
//! [`agent_conformance_tests!`](crate::agent_conformance_tests):
//!
//! ```ignore
//! writer_storage::agent_conformance_tests!(MyHarness);
//! ```
//!
//! Every title, message, and snapshot is synthetic.

use std::future::Future;
use std::sync::Arc;

use writer_domain::{
    AgentSettings, AuditErrorCode, AuditOutcome, AuditRecord, BackgroundAgent, BlockKind, Conflict,
    CursorError, DismissalId, Finding, FindingId, FindingPassage, FindingWithAudit, FindingsUpdate,
    ItemId, Markdown, NewDismissal, NewThread, NewTurn, PageQuery, PinnedFinding, PinnedPassage,
    ReadSource, ReadSourceKind, ReadingScope, ReplyMetrics, ReviewedPassageHash, ThreadId,
    ThreadListQuery, Title, TriggerKind, TurnAddedDocument, TurnCompletion, TurnId, TurnInitiator,
    TurnSelection, TurnStatus, WhatItRead,
};

use crate::{AgentStore, StoreError, revision_of, snapshot_id_of};

/// Opens a backend in an isolated location for one conformance case.
pub trait AgentHarness: Sized + Send + 'static {
    /// A fresh, empty store in a new isolated location.
    fn open() -> impl Future<Output = Self> + Send;

    /// The open agent store.
    fn agent_store(&self) -> Arc<dyn AgentStore>;

    /// Closes the store and opens it again from the same location.
    fn reopen(self) -> impl Future<Output = Self> + Send;
}

/// Expands every `AgentStore` conformance case into a `#[tokio::test]` for a
/// harness.
#[macro_export]
macro_rules! agent_conformance_tests {
    ($harness:ty) => {
        $crate::agent_conformance_tests!(@cases $harness;
            snapshots_deduplicate_by_sha256_and_survive_reopen,
            threads_create_idempotently_by_thread_id_and_finding_id,
            list_threads_orders_by_last_activity_and_paginates_with_cursors,
            turns_persist_in_sequence_order_with_pagination_and_audit,
            begin_turn_rejects_duplicate_turn_id_and_missing_snapshots,
            mark_thread_read_toggles_unread_and_survives_reopen,
            delete_thread_removes_everything_and_gcs_unreferenced_snapshots,
            on_documents_deleted_marks_threads_and_preserves_snapshots,
            export_and_import_agent_state_round_trip,
            findings_replace_audit_delete_and_gc_superseded_snapshots,
            dismissals_create_idempotently_clear_findings_and_suppress_replacements,
            reviewed_hashes_record_prune_and_survive_reopen,
            settings_persist_pause_across_reopen,
        );
    };
    (@cases $harness:ty; $($case:ident),+ $(,)?) => {
        $(
            #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
            async fn $case() {
                $crate::agent_conformance::$case::<$harness>().await;
            }
        )+
    };
}

fn doc_id(n: u32) -> ItemId {
    ItemId::parse(&format!("a0000000-0000-4000-8000-{n:012x}")).expect("valid UUID")
}

fn thread_id(n: u32) -> ThreadId {
    ThreadId::parse(&format!("b0000000-0000-4000-8000-{n:012x}")).expect("valid UUID")
}

fn turn_id(n: u32) -> TurnId {
    TurnId::parse(&format!("c0000000-0000-4000-8000-{n:012x}")).expect("valid UUID")
}

fn finding_id(n: u32) -> FindingId {
    FindingId::parse(&format!("d0000000-0000-4000-8000-{n:012x}")).expect("valid UUID")
}

fn dismissal_id(n: u32) -> DismissalId {
    DismissalId::parse(&format!("e0000000-0000-4000-8000-{n:012x}")).expect("valid UUID")
}

fn title(text: &str) -> Title {
    Title::parse(text).expect("valid title")
}

fn markdown(text: &str) -> Markdown {
    Markdown::parse(text).expect("valid markdown")
}

fn sample_what_it_read(doc: &ItemId, snap: &writer_domain::SnapshotId, model: &str) -> WhatItRead {
    WhatItRead {
        sources: vec![ReadSource {
            kind: ReadSourceKind::Document,
            document_id: Some(doc.clone()),
            title: Some("Harbor Scene".to_owned()),
            scope: Some(ReadingScope::Whole),
            snapshot_id: Some(snap.clone()),
            artifact_kind: None,
            word_count: 10,
            label: "Harbor Scene · whole · 10 words".to_owned(),
        }],
        reason: "Writer message in chat thread".to_owned(),
        trigger: TriggerKind::WriterMessage,
        model: model.to_owned(),
        prompt_version: Some("conversation-grounded@c0a3c0b9f874".to_owned()),
        total_words: 10,
        dropped_history_turns: 0,
    }
}

pub async fn snapshots_deduplicate_by_sha256_and_survive_reopen<H: AgentHarness>() {
    let harness = H::open().await;
    let store = harness.agent_store();

    let prose = "The keeper climbed the stairs twice before lighting the lamp.\n";
    let first = store.put_snapshot(markdown(prose)).await.unwrap();
    let second = store.put_snapshot(markdown(prose)).await.unwrap();
    assert_eq!(first.snapshot_id, second.snapshot_id);
    assert_eq!(first.snapshot_id, snapshot_id_of(prose.as_bytes()));
    assert!(
        first
            .snapshot_id
            .as_str()
            .starts_with(revision_of(prose.as_bytes()).as_str())
    );
    assert_eq!(first.created_at, second.created_at);
    assert_eq!(first.content.as_str(), prose);
    assert_eq!(first.byte_length as usize, prose.len());
    assert_eq!(first.word_count, 10);

    let other = store
        .put_snapshot(markdown("Rain rattled on the harbor pier.\n"))
        .await
        .unwrap();
    assert_ne!(first.snapshot_id, other.snapshot_id);

    drop(store);
    let harness = harness.reopen().await;
    let store = harness.agent_store();
    let loaded = store.get_snapshot(&first.snapshot_id).await.unwrap();
    assert_eq!(loaded.content.as_str(), prose);
    assert_eq!(loaded.snapshot_id, first.snapshot_id);

    let missing = snapshot_id_of(b"never stored");
    assert!(matches!(
        store.get_snapshot(&missing).await,
        Err(StoreError::NotFound)
    ));
}

pub async fn threads_create_idempotently_by_thread_id_and_finding_id<H: AgentHarness>() {
    let harness = H::open().await;
    let store = harness.agent_store();

    let pinned = PinnedFinding {
        finding_id: finding_id(1),
        agent: "weakProse".to_owned(),
        quote: "The lantern was very bright.".to_owned(),
        note: "Tighten the phrasing.".to_owned(),
        passages: vec![PinnedPassage {
            document_id: doc_id(1),
            content_hash: "abc123".to_owned(),
            block_kind: "paragraph".to_owned(),
            quote: "The lantern was very bright.".to_owned(),
            snapshot_id: None,
        }],
    };

    let created = store
        .create_thread(NewThread {
            id: thread_id(1),
            document_id: doc_id(1),
            document_title: title("Chapter 1"),
            finding_id: Some(finding_id(1)),
            pinned_finding: Some(pinned.clone()),
            title: title("Weak prose discussion"),
        })
        .await
        .unwrap();
    assert!(created.is_new());
    let first_thread = created.into_thread();
    assert_eq!(first_thread.pinned_finding, Some(pinned.clone()));

    // Same threadId returns Existing
    let replay_by_id = store
        .create_thread(NewThread {
            id: thread_id(1),
            document_id: doc_id(1),
            document_title: title("Changed Title"),
            finding_id: None,
            pinned_finding: None,
            title: title("Ignored"),
        })
        .await
        .unwrap();
    assert!(!replay_by_id.is_new());
    assert_eq!(replay_by_id.thread().id, thread_id(1));
    assert_eq!(
        replay_by_id.thread().title.as_str(),
        "Weak prose discussion"
    );

    // Different threadId with same findingId returns the original thread
    let replay_by_finding = store
        .create_thread(NewThread {
            id: thread_id(2),
            document_id: doc_id(1),
            document_title: title("Chapter 1"),
            finding_id: Some(finding_id(1)),
            pinned_finding: Some(pinned),
            title: title("Duplicate finding handoff"),
        })
        .await
        .unwrap();
    assert!(!replay_by_finding.is_new());
    assert_eq!(replay_by_finding.thread().id, thread_id(1));

    drop(store);
    let harness = harness.reopen().await;
    let store = harness.agent_store();
    let fetched = store.get_thread(thread_id(1)).await.unwrap();
    assert_eq!(fetched, first_thread);
    assert!(matches!(
        store.get_thread(thread_id(99)).await,
        Err(StoreError::NotFound)
    ));
}

pub async fn list_threads_orders_by_last_activity_and_paginates_with_cursors<H: AgentHarness>() {
    let harness = H::open().await;
    let store = harness.agent_store();

    for n in 1..=5 {
        let doc = if n <= 3 { doc_id(1) } else { doc_id(2) };
        store
            .create_thread(NewThread {
                id: thread_id(n),
                document_id: doc,
                document_title: title(&format!("Doc {n}")),
                finding_id: None,
                pinned_finding: None,
                title: title(&format!("Thread {n}")),
            })
            .await
            .unwrap();
    }

    // All chats ordered newest activity first (5, 4, 3, 2, 1), paginated by 2.
    let page1 = store
        .list_threads(ThreadListQuery {
            document_id: None,
            cursor: None,
            limit: Some(2),
        })
        .await
        .unwrap();
    assert_eq!(
        page1.items.iter().map(|t| t.id.clone()).collect::<Vec<_>>(),
        vec![thread_id(5), thread_id(4)]
    );
    assert!(page1.next_cursor.is_some());

    // Mismatched cursor (passing an all-chats cursor to a document filter) fails.
    assert!(matches!(
        store
            .list_threads(ThreadListQuery {
                document_id: Some(doc_id(1)),
                cursor: page1.next_cursor.clone(),
                limit: Some(2),
            })
            .await,
        Err(StoreError::InvalidCursor(CursorError::InvalidCursor))
    ));

    // Invalid limit fails.
    assert!(matches!(
        store
            .list_threads(ThreadListQuery {
                document_id: None,
                cursor: None,
                limit: Some(0),
            })
            .await,
        Err(StoreError::InvalidCursor(CursorError::InvalidLimit))
    ));

    let page2 = store
        .list_threads(ThreadListQuery {
            document_id: None,
            cursor: page1.next_cursor,
            limit: Some(2),
        })
        .await
        .unwrap();
    assert_eq!(
        page2.items.iter().map(|t| t.id.clone()).collect::<Vec<_>>(),
        vec![thread_id(3), thread_id(2)]
    );
    assert!(page2.next_cursor.is_some());

    let page3 = store
        .list_threads(ThreadListQuery {
            document_id: None,
            cursor: page2.next_cursor,
            limit: Some(2),
        })
        .await
        .unwrap();
    assert_eq!(
        page3.items.iter().map(|t| t.id.clone()).collect::<Vec<_>>(),
        vec![thread_id(1)]
    );
    assert!(page3.next_cursor.is_none());

    // Filtered by doc_id(1)
    let doc1 = store
        .list_threads(ThreadListQuery {
            document_id: Some(doc_id(1)),
            cursor: None,
            limit: None,
        })
        .await
        .unwrap();
    assert_eq!(
        doc1.items.iter().map(|t| t.id.clone()).collect::<Vec<_>>(),
        vec![thread_id(3), thread_id(2), thread_id(1)]
    );
}

pub async fn turns_persist_in_sequence_order_with_pagination_and_audit<H: AgentHarness>() {
    let harness = H::open().await;
    let store = harness.agent_store();

    let snap1 = store
        .put_snapshot(markdown("First draft of the harbor scene.\n"))
        .await
        .unwrap();
    let snap2 = store
        .put_snapshot(markdown("Second edited draft of the harbor scene.\n"))
        .await
        .unwrap();
    let ctx_snap = store
        .put_snapshot(markdown("Background notes about the harbor tide.\n"))
        .await
        .unwrap();

    store
        .create_thread(NewThread {
            id: thread_id(1),
            document_id: doc_id(1),
            document_title: title("Harbor Scene"),
            finding_id: None,
            pinned_finding: None,
            title: title("Harbor feedback"),
        })
        .await
        .unwrap();

    let wir1 = sample_what_it_read(&doc_id(1), &snap1.snapshot_id, "gemma4:31b-mlx");
    let started1 = store
        .begin_turn(NewTurn {
            id: turn_id(1),
            thread_id: thread_id(1),
            initiator: TurnInitiator::Writer,
            user_message: "How can I tighten the opening?".to_owned(),
            document_title: Some(title("Harbor Scene")),
            document_snapshot_id: snap1.snapshot_id.clone(),
            draft_snapshot_id: snap1.snapshot_id.clone(),
            continued_against_current_draft: false,
            selection: Some(TurnSelection {
                text: "First draft".to_owned(),
            }),
            added_documents: vec![TurnAddedDocument {
                document_id: doc_id(2),
                title: title("Tide Notes"),
                snapshot_id: ctx_snap.snapshot_id.clone(),
                word_count: 6,
            }],
            what_it_read: wir1.clone(),
            prompt_digest: Some("a".repeat(64)),
            snapshots: vec![],
        })
        .await
        .unwrap();
    assert_eq!(started1.sequence, 1);
    assert_eq!(started1.status, TurnStatus::Streaming);

    // Second concurrent begin_turn on streaming thread returns Conflict::StreamActive
    let conflict = store
        .begin_turn(NewTurn {
            id: turn_id(2),
            thread_id: thread_id(1),
            initiator: TurnInitiator::Writer,
            user_message: "Another question".to_owned(),
            document_title: None,
            document_snapshot_id: snap1.snapshot_id.clone(),
            draft_snapshot_id: snap1.snapshot_id.clone(),
            continued_against_current_draft: false,
            selection: None,
            added_documents: vec![],
            what_it_read: wir1.clone(),
            prompt_digest: None,
            snapshots: vec![],
        })
        .await;
    assert!(matches!(
        conflict,
        Err(StoreError::Conflict(Conflict::StreamActive))
    ));

    let finished1 = store
        .finish_turn(TurnCompletion {
            thread_id: thread_id(1),
            turn_id: turn_id(1),
            assistant_reply: "Start directly with the bell.".to_owned(),
            status: TurnStatus::Completed,
            error_code: None,
            what_it_read: wir1,
            prompt_digest: Some("a".repeat(64)),
            metrics: Some(ReplyMetrics {
                first_token_ms: Some(1200),
                total_ms: Some(3400),
                load_ms: Some(0),
                prompt_eval_ms: Some(900),
                eval_ms: Some(2200),
                prompt_tokens: Some(450),
                output_tokens: Some(85),
            }),
            document_snapshot_id: snap1.snapshot_id.clone(),
            draft_snapshot_id: snap1.snapshot_id.clone(),
        })
        .await
        .unwrap();
    assert_eq!(finished1.status, TurnStatus::Completed);
    assert!(finished1.completed_at.is_some());

    // Turn 2 against edited draft (stopped with partial reply)
    let wir2 = sample_what_it_read(&doc_id(1), &snap2.snapshot_id, "gemma4:31b-mlx");
    let started2 = store
        .begin_turn(NewTurn {
            id: turn_id(2),
            thread_id: thread_id(1),
            initiator: TurnInitiator::Writer,
            user_message: "Check my revision.".to_owned(),
            document_title: None,
            document_snapshot_id: snap2.snapshot_id.clone(),
            draft_snapshot_id: snap2.snapshot_id.clone(),
            continued_against_current_draft: true,
            selection: None,
            added_documents: vec![],
            what_it_read: wir2.clone(),
            prompt_digest: Some("a".repeat(64)),
            snapshots: vec![],
        })
        .await
        .unwrap();
    assert_eq!(started2.sequence, 2);
    assert!(started2.continued_against_current_draft);

    store
        .finish_turn(TurnCompletion {
            thread_id: thread_id(1),
            turn_id: turn_id(2),
            assistant_reply: "The second draft opens".to_owned(),
            status: TurnStatus::Stopped,
            error_code: None,
            what_it_read: wir2,
            prompt_digest: Some("a".repeat(64)),
            metrics: None,
            document_snapshot_id: snap2.snapshot_id.clone(),
            draft_snapshot_id: snap2.snapshot_id.clone(),
        })
        .await
        .unwrap();

    // Turn 3 failed with UpstreamTimeout
    let wir3 = sample_what_it_read(&doc_id(1), &snap2.snapshot_id, "gemma4:31b-mlx");
    store
        .begin_turn(NewTurn {
            id: turn_id(3),
            thread_id: thread_id(1),
            initiator: TurnInitiator::Writer,
            user_message: "Try once more.".to_owned(),
            document_title: None,
            document_snapshot_id: snap2.snapshot_id.clone(),
            draft_snapshot_id: snap2.snapshot_id.clone(),
            continued_against_current_draft: false,
            selection: None,
            added_documents: vec![],
            what_it_read: wir3.clone(),
            prompt_digest: None,
            snapshots: vec![],
        })
        .await
        .unwrap();
    store
        .finish_turn(TurnCompletion {
            thread_id: thread_id(1),
            turn_id: turn_id(3),
            assistant_reply: String::new(),
            status: TurnStatus::Failed,
            error_code: Some(AuditErrorCode::UpstreamTimeout),
            what_it_read: wir3,
            prompt_digest: None,
            metrics: None,
            document_snapshot_id: snap2.snapshot_id.clone(),
            draft_snapshot_id: snap2.snapshot_id.clone(),
        })
        .await
        .unwrap();

    // Reopen and verify turns, pagination, thread snapshots, and audit survive restart.
    drop(store);
    let harness = harness.reopen().await;
    let store = harness.agent_store();

    let thread = store.get_thread(thread_id(1)).await.unwrap();
    assert_eq!(thread.turn_count, 3);
    assert!(!thread.streaming);
    assert!(thread.unread);
    assert_eq!(thread.last_turn_draft_snapshot_id, Some(snap2.snapshot_id));

    let p1 = store
        .list_turns(
            thread_id(1),
            PageQuery {
                cursor: None,
                limit: Some(2),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        p1.items.iter().map(|t| t.sequence).collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert!(p1.next_cursor.is_some());

    let p2 = store
        .list_turns(
            thread_id(1),
            PageQuery {
                cursor: p1.next_cursor,
                limit: Some(2),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        p2.items.iter().map(|t| t.sequence).collect::<Vec<_>>(),
        vec![3]
    );
    assert_eq!(p2.items[0].status, TurnStatus::Failed);
    assert_eq!(
        p2.items[0].error_code,
        Some(AuditErrorCode::UpstreamTimeout)
    );
    assert!(p2.next_cursor.is_none());

    let audits = store.thread_audit(thread_id(1)).await.unwrap();
    assert_eq!(audits.len(), 3);
    assert_eq!(audits[0].audit.outcome, AuditOutcome::Completed);
    assert_eq!(
        audits[0].audit.metrics.as_ref().unwrap().output_tokens,
        Some(85)
    );
    assert_eq!(audits[1].audit.outcome, AuditOutcome::Stopped);
    assert_eq!(audits[2].audit.outcome, AuditOutcome::Failed);
    assert_eq!(
        audits[2].audit.error_code,
        Some(AuditErrorCode::UpstreamTimeout)
    );
}

pub async fn mark_thread_read_toggles_unread_and_survives_reopen<H: AgentHarness>() {
    let harness = H::open().await;
    let store = harness.agent_store();

    let snap = store
        .put_snapshot(markdown("Harbor lights.\n"))
        .await
        .unwrap();
    store
        .create_thread(NewThread {
            id: thread_id(1),
            document_id: doc_id(1),
            document_title: title("Harbor"),
            finding_id: None,
            pinned_finding: None,
            title: title("Unread test"),
        })
        .await
        .unwrap();

    let wir = sample_what_it_read(&doc_id(1), &snap.snapshot_id, "scripted");
    store
        .begin_turn(NewTurn {
            id: turn_id(1),
            thread_id: thread_id(1),
            initiator: TurnInitiator::Writer,
            user_message: "Ping".to_owned(),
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
    store
        .finish_turn(TurnCompletion {
            thread_id: thread_id(1),
            turn_id: turn_id(1),
            assistant_reply: "Pong".to_owned(),
            status: TurnStatus::Completed,
            error_code: None,
            what_it_read: wir,
            prompt_digest: None,
            metrics: None,
            document_snapshot_id: snap.snapshot_id.clone(),
            draft_snapshot_id: snap.snapshot_id.clone(),
        })
        .await
        .unwrap();
    assert!(store.get_thread(thread_id(1)).await.unwrap().unread);

    let cleared = store.mark_thread_read(thread_id(1), true).await.unwrap();
    assert!(!cleared.unread);

    drop(store);
    let harness = harness.reopen().await;
    let store = harness.agent_store();
    assert!(!store.get_thread(thread_id(1)).await.unwrap().unread);
}

pub async fn delete_thread_removes_everything_and_gcs_unreferenced_snapshots<H: AgentHarness>() {
    let harness = H::open().await;
    let store = harness.agent_store();

    let shared = store
        .put_snapshot(markdown("Shared chapter prose.\n"))
        .await
        .unwrap();
    let unique = store
        .put_snapshot(markdown("Draft read only by thread one.\n"))
        .await
        .unwrap();

    for n in [1u32, 2u32] {
        store
            .create_thread(NewThread {
                id: thread_id(n),
                document_id: doc_id(1),
                document_title: title("Chapter"),
                finding_id: None,
                pinned_finding: None,
                title: title(&format!("Thread {n}")),
            })
            .await
            .unwrap();
    }

    // Thread 1 references both `shared` and `unique`.
    let wir1 = sample_what_it_read(&doc_id(1), &unique.snapshot_id, "scripted");
    store
        .begin_turn(NewTurn {
            id: turn_id(1),
            thread_id: thread_id(1),
            initiator: TurnInitiator::Writer,
            user_message: "Q1".to_owned(),
            document_title: None,
            document_snapshot_id: unique.snapshot_id.clone(),
            draft_snapshot_id: unique.snapshot_id.clone(),
            continued_against_current_draft: false,
            selection: None,
            added_documents: vec![TurnAddedDocument {
                document_id: doc_id(2),
                title: title("Shared"),
                snapshot_id: shared.snapshot_id.clone(),
                word_count: 3,
            }],
            what_it_read: wir1,
            prompt_digest: None,
            snapshots: vec![],
        })
        .await
        .unwrap();

    // Thread 2 references only `shared`.
    let wir2 = sample_what_it_read(&doc_id(1), &shared.snapshot_id, "scripted");
    store
        .begin_turn(NewTurn {
            id: turn_id(2),
            thread_id: thread_id(2),
            initiator: TurnInitiator::Writer,
            user_message: "Q2".to_owned(),
            document_title: None,
            document_snapshot_id: shared.snapshot_id.clone(),
            draft_snapshot_id: shared.snapshot_id.clone(),
            continued_against_current_draft: false,
            selection: None,
            added_documents: vec![],
            what_it_read: wir2,
            prompt_digest: None,
            snapshots: vec![],
        })
        .await
        .unwrap();

    // Deleting thread 1 removes `unique`, keeps `shared`.
    store.delete_thread(thread_id(1)).await.unwrap();
    assert!(matches!(
        store.get_thread(thread_id(1)).await,
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        store.list_turns(thread_id(1), PageQuery::default()).await,
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        store.thread_audit(thread_id(1)).await,
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        store.get_snapshot(&unique.snapshot_id).await,
        Err(StoreError::NotFound)
    ));
    assert!(store.get_snapshot(&shared.snapshot_id).await.is_ok());

    // Deleting thread 2 removes `shared` too.
    store.delete_thread(thread_id(2)).await.unwrap();
    assert!(matches!(
        store.get_snapshot(&shared.snapshot_id).await,
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        store.delete_thread(thread_id(2)).await,
        Err(StoreError::NotFound)
    ));
}

pub async fn on_documents_deleted_marks_threads_and_preserves_snapshots<H: AgentHarness>() {
    let harness = H::open().await;
    let store = harness.agent_store();

    let snap = store
        .put_snapshot(markdown("Text from a soon-deleted chapter.\n"))
        .await
        .unwrap();

    store
        .create_thread(NewThread {
            id: thread_id(1),
            document_id: doc_id(1),
            document_title: title("Doomed Chapter"),
            finding_id: None,
            pinned_finding: None,
            title: title("Thread on doc 1"),
        })
        .await
        .unwrap();
    store
        .create_thread(NewThread {
            id: thread_id(2),
            document_id: doc_id(2),
            document_title: title("Surviving Chapter"),
            finding_id: None,
            pinned_finding: None,
            title: title("Thread on doc 2"),
        })
        .await
        .unwrap();

    let wir = sample_what_it_read(&doc_id(1), &snap.snapshot_id, "scripted");
    store
        .begin_turn(NewTurn {
            id: turn_id(1),
            thread_id: thread_id(1),
            initiator: TurnInitiator::Writer,
            user_message: "Question".to_owned(),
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
    store
        .finish_turn(TurnCompletion {
            thread_id: thread_id(1),
            turn_id: turn_id(1),
            assistant_reply: "Answer".to_owned(),
            status: TurnStatus::Completed,
            error_code: None,
            what_it_read: wir,
            prompt_digest: None,
            metrics: None,
            document_snapshot_id: snap.snapshot_id.clone(),
            draft_snapshot_id: snap.snapshot_id.clone(),
        })
        .await
        .unwrap();

    store.on_documents_deleted(&[doc_id(1)], &[]).await.unwrap();

    drop(store);
    let harness = harness.reopen().await;
    let store = harness.agent_store();

    let t1 = store.get_thread(thread_id(1)).await.unwrap();
    assert!(t1.document_deleted);
    assert_eq!(t1.document_title.as_str(), "Doomed Chapter");
    let t2 = store.get_thread(thread_id(2)).await.unwrap();
    assert!(!t2.document_deleted);

    let loaded_snap = store.get_snapshot(&snap.snapshot_id).await.unwrap();
    assert_eq!(
        loaded_snap.content.as_str(),
        "Text from a soon-deleted chapter.\n"
    );
}

pub async fn export_and_import_agent_state_round_trip<H: AgentHarness>() {
    let source = H::open().await;
    let src_store = source.agent_store();

    let snap = src_store
        .put_snapshot(markdown("Salt air clung to the iron rail.\n"))
        .await
        .unwrap();
    src_store
        .create_thread(NewThread {
            id: thread_id(1),
            document_id: doc_id(1),
            document_title: title("Dockyard"),
            finding_id: None,
            pinned_finding: None,
            title: title("Dockyard pacing"),
        })
        .await
        .unwrap();
    let wir = sample_what_it_read(&doc_id(1), &snap.snapshot_id, "scripted");
    src_store
        .begin_turn(NewTurn {
            id: turn_id(1),
            thread_id: thread_id(1),
            initiator: TurnInitiator::Writer,
            user_message: "Develop this scene.".to_owned(),
            document_title: None,
            document_snapshot_id: snap.snapshot_id.clone(),
            draft_snapshot_id: snap.snapshot_id.clone(),
            continued_against_current_draft: false,
            selection: None,
            added_documents: vec![],
            what_it_read: wir.clone(),
            prompt_digest: Some("b".repeat(64)),
            snapshots: vec![],
        })
        .await
        .unwrap();
    src_store
        .finish_turn(TurnCompletion {
            thread_id: thread_id(1),
            turn_id: turn_id(1),
            assistant_reply: "Expand the dockmaster's hesitation.".to_owned(),
            status: TurnStatus::Completed,
            error_code: None,
            what_it_read: wir,
            prompt_digest: Some("b".repeat(64)),
            metrics: None,
            document_snapshot_id: snap.snapshot_id.clone(),
            draft_snapshot_id: snap.snapshot_id.clone(),
        })
        .await
        .unwrap();

    let dump = src_store.export_agent_state().await.unwrap();
    assert_eq!(dump.snapshots.len(), 1);
    assert_eq!(dump.threads.len(), 1);
    assert_eq!(dump.threads[0].turns.len(), 1);

    let target = H::open().await;
    let dst_store = target.agent_store();
    dst_store.import_agent_state(dump.clone()).await.unwrap();

    drop(dst_store);
    let target = target.reopen().await;
    let dst_store = target.agent_store();
    let round_tripped = dst_store.export_agent_state().await.unwrap();
    assert_eq!(round_tripped, dump);
    assert_eq!(
        dst_store
            .get_snapshot(&snap.snapshot_id)
            .await
            .unwrap()
            .content
            .as_str(),
        "Salt air clung to the iron rail.\n"
    );
}

fn sample_finding(
    fid: FindingId,
    doc: ItemId,
    agent: BackgroundAgent,
    content_hash: &str,
    quote: &str,
    snap_id: writer_domain::SnapshotId,
) -> FindingWithAudit {
    let what_it_read = WhatItRead {
        sources: vec![ReadSource {
            kind: ReadSourceKind::Document,
            document_id: Some(doc.clone()),
            title: Some("Harbor Scene".to_owned()),
            scope: Some(ReadingScope::Whole),
            snapshot_id: Some(snap_id.clone()),
            artifact_kind: None,
            word_count: 12,
            label: "Harbor Scene · 1 changed paragraph · 12 words".to_owned(),
        }],
        reason: format!("Pause review by {} on 1 changed paragraph", agent.label()),
        trigger: TriggerKind::TypingPause,
        model: "scripted".to_owned(),
        prompt_version: Some("weak-prose@123456789abc".to_owned()),
        total_words: 12,
        dropped_history_turns: 0,
    };
    let finding = Finding {
        id: fid,
        document_id: doc.clone(),
        agent,
        category: agent.category(),
        confidence: 0.9,
        note: "Tighten the stock phrasing.".to_owned(),
        passages: vec![FindingPassage {
            document_id: doc,
            content_hash: content_hash.to_owned(),
            block_kind: BlockKind::Paragraph,
            quote: quote.to_owned(),
            snapshot_id: snap_id,
        }],
        what_it_read: what_it_read.clone(),
        created_at: String::new(),
    };
    let audit = AuditRecord {
        what_it_read,
        prompt_digest: Some("a".repeat(64)),
        outcome: AuditOutcome::Completed,
        error_code: None,
        started_at: "2026-12-03T10:00:00.000000Z".to_owned(),
        completed_at: Some("2026-12-03T10:00:02.000000Z".to_owned()),
        metrics: Some(ReplyMetrics {
            first_token_ms: Some(400),
            total_ms: Some(1200),
            load_ms: Some(0),
            prompt_eval_ms: Some(300),
            eval_ms: Some(900),
            prompt_tokens: Some(150),
            output_tokens: Some(45),
        }),
    };
    FindingWithAudit { finding, audit }
}

pub async fn findings_replace_audit_delete_and_gc_superseded_snapshots<H: AgentHarness>() {
    let harness = H::open().await;
    let store = harness.agent_store();

    let draft1 = markdown("Her blood ran cold as fear gripped her heart.\n");
    let snap1_id = snapshot_id_of(draft1.as_str().as_bytes());
    let f1 = sample_finding(
        finding_id(1),
        doc_id(1),
        BackgroundAgent::WeakProse,
        "hash-p1",
        "Her blood ran cold as fear gripped her heart.",
        snap1_id.clone(),
    );

    let saved = store
        .replace_document_findings(FindingsUpdate {
            document_id: doc_id(1),
            replaced_agents: vec![BackgroundAgent::WeakProse],
            replaced_passage_hashes: Some(vec!["hash-p1".to_owned()]),
            active_passage_hashes: Some(vec!["hash-p1".to_owned()]),
            findings: vec![f1],
            snapshots: vec![draft1],
        })
        .await
        .unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].id, finding_id(1));
    assert!(store.get_snapshot(&snap1_id).await.is_ok());

    // Audit returns full metrics and prompt digest.
    let audit = store.finding_audit(finding_id(1)).await.unwrap();
    assert_eq!(audit.outcome, AuditOutcome::Completed);
    assert_eq!(audit.metrics.unwrap().output_tokens, Some(45));

    // Re-emitting a finding with the same deterministic ID over unchanged text must
    // keep its snapshot owned and readable (e.g., after a prompt-version change).
    let f1_same_snap = sample_finding(
        finding_id(1),
        doc_id(1),
        BackgroundAgent::WeakProse,
        "hash-p1",
        "Her blood ran cold as fear gripped her heart.",
        snap1_id.clone(),
    );
    let reemitted_same = store
        .replace_document_findings(FindingsUpdate {
            document_id: doc_id(1),
            replaced_agents: vec![BackgroundAgent::WeakProse],
            replaced_passage_hashes: Some(vec!["hash-p1".to_owned()]),
            active_passage_hashes: Some(vec!["hash-p1".to_owned()]),
            findings: vec![f1_same_snap],
            snapshots: vec![markdown("Her blood ran cold as fear gripped her heart.\n")],
        })
        .await
        .unwrap();
    assert_eq!(reemitted_same.len(), 1);
    assert_eq!(reemitted_same[0].id, finding_id(1));
    assert!(store.get_snapshot(&snap1_id).await.is_ok());

    // Re-emitting a finding with the same ID over an edited paragraph must prune the
    // old snapshot while keeping the new snapshot owned and readable.
    let draft1_edited =
        markdown("Her blood ran cold as fear gripped her heart. Rain tapped the sill.\n");
    let snap1_edited_id = snapshot_id_of(draft1_edited.as_str().as_bytes());
    let f1_new_snap = sample_finding(
        finding_id(1),
        doc_id(1),
        BackgroundAgent::WeakProse,
        "hash-p1-edited",
        "Her blood ran cold as fear gripped her heart.",
        snap1_edited_id.clone(),
    );
    let reemitted_new = store
        .replace_document_findings(FindingsUpdate {
            document_id: doc_id(1),
            replaced_agents: vec![BackgroundAgent::WeakProse],
            replaced_passage_hashes: Some(vec!["hash-p1-edited".to_owned()]),
            active_passage_hashes: Some(vec!["hash-p1-edited".to_owned()]),
            findings: vec![f1_new_snap],
            snapshots: vec![draft1_edited],
        })
        .await
        .unwrap();
    assert_eq!(reemitted_new.len(), 1);
    assert_eq!(reemitted_new[0].id, finding_id(1));
    assert!(matches!(
        store.get_snapshot(&snap1_id).await,
        Err(StoreError::NotFound)
    ));
    assert!(store.get_snapshot(&snap1_edited_id).await.is_ok());

    // Replacing with a new draft immediately prunes the superseded finding-only snapshot.
    let draft2 = markdown("Cold sweat beaded on her collar.\n");
    let snap2_id = snapshot_id_of(draft2.as_str().as_bytes());
    let f2 = sample_finding(
        finding_id(2),
        doc_id(1),
        BackgroundAgent::WeakProse,
        "hash-p2",
        "Cold sweat beaded on her collar.",
        snap2_id.clone(),
    );
    let replaced = store
        .replace_document_findings(FindingsUpdate {
            document_id: doc_id(1),
            replaced_agents: vec![BackgroundAgent::WeakProse],
            replaced_passage_hashes: None,
            active_passage_hashes: Some(vec!["hash-p2".to_owned()]),
            findings: vec![f2],
            snapshots: vec![draft2],
        })
        .await
        .unwrap();
    assert_eq!(replaced.len(), 1);
    assert_eq!(replaced[0].id, finding_id(2));
    assert!(matches!(
        store.get_snapshot(&snap1_edited_id).await,
        Err(StoreError::NotFound)
    ));
    assert!(store.get_snapshot(&snap2_id).await.is_ok());

    // Reopen preserves active findings and audit.
    drop(store);
    let harness = harness.reopen().await;
    let store = harness.agent_store();
    let listed = store.list_document_findings(doc_id(1)).await.unwrap();
    assert_eq!(listed.items.len(), 1);
    assert_eq!(listed.items[0].id, finding_id(2));
    assert!(store.finding_audit(finding_id(2)).await.is_ok());

    // Deleting the finding removes it and GCs snap2.
    store.delete_finding(finding_id(2)).await.unwrap();
    assert!(
        store
            .list_document_findings(doc_id(1))
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert!(matches!(
        store.get_snapshot(&snap2_id).await,
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        store.delete_finding(finding_id(2)).await,
        Err(StoreError::NotFound)
    ));
}

pub async fn dismissals_create_idempotently_clear_findings_and_suppress_replacements<
    H: AgentHarness,
>() {
    let harness = H::open().await;
    let store = harness.agent_store();

    let quote = "Her blood ran cold as fear gripped her heart.";
    let draft = markdown(&format!("{quote}\n"));
    let snap_id = snapshot_id_of(draft.as_str().as_bytes());
    let quote_sha = snapshot_id_of(quote.as_bytes()).as_str().to_owned();

    let f1 = sample_finding(
        finding_id(1),
        doc_id(1),
        BackgroundAgent::WeakProse,
        "hash-p1",
        quote,
        snap_id.clone(),
    );
    let f2 = sample_finding(
        finding_id(2),
        doc_id(1),
        BackgroundAgent::Clarity,
        "hash-p1",
        quote,
        snap_id.clone(),
    );
    store
        .replace_document_findings(FindingsUpdate {
            document_id: doc_id(1),
            replaced_agents: vec![],
            replaced_passage_hashes: None,
            active_passage_hashes: Some(vec!["hash-p1".to_owned()]),
            findings: vec![f1, f2],
            snapshots: vec![draft.clone()],
        })
        .await
        .unwrap();

    // Dismissing WeakProse on quote clears f1 but leaves Clarity f2 intact.
    let created = store
        .create_dismissal(NewDismissal {
            id: dismissal_id(1),
            document_id: doc_id(1),
            agent: BackgroundAgent::WeakProse,
            quote: quote.to_owned(),
            quote_sha256: quote_sha.clone(),
        })
        .await
        .unwrap();
    assert!(created.is_new());

    // Repeating with another dismissal ID returns the existing dismissal idempotently.
    let dup = store
        .create_dismissal(NewDismissal {
            id: dismissal_id(2),
            document_id: doc_id(1),
            agent: BackgroundAgent::WeakProse,
            quote: quote.to_owned(),
            quote_sha256: quote_sha.clone(),
        })
        .await
        .unwrap();
    assert!(!dup.is_new());
    assert_eq!(dup.dismissal().id, dismissal_id(1));

    let active = store.list_document_findings(doc_id(1)).await.unwrap().items;
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].agent, BackgroundAgent::Clarity);

    // Re-submitting a WeakProse finding for the dismissed quote stays suppressed.
    let f3 = sample_finding(
        finding_id(3),
        doc_id(1),
        BackgroundAgent::WeakProse,
        "hash-p1",
        quote,
        snap_id.clone(),
    );
    let after = store
        .replace_document_findings(FindingsUpdate {
            document_id: doc_id(1),
            replaced_agents: vec![BackgroundAgent::WeakProse],
            replaced_passage_hashes: Some(vec!["hash-p1".to_owned()]),
            active_passage_hashes: Some(vec!["hash-p1".to_owned()]),
            findings: vec![f3],
            snapshots: vec![draft],
        })
        .await
        .unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].agent, BackgroundAgent::Clarity);

    // Deleting the dismissal works and returns NotFound on repeat.
    assert_eq!(store.list_dismissals(doc_id(1)).await.unwrap().len(), 1);
    store
        .delete_dismissal(doc_id(1), dismissal_id(1))
        .await
        .unwrap();
    assert!(store.list_dismissals(doc_id(1)).await.unwrap().is_empty());
    assert!(matches!(
        store.delete_dismissal(doc_id(1), dismissal_id(1)).await,
        Err(StoreError::NotFound)
    ));
}

pub async fn reviewed_hashes_record_prune_and_survive_reopen<H: AgentHarness>() {
    let harness = H::open().await;
    let store = harness.agent_store();

    store
        .record_reviewed_hashes(
            doc_id(1),
            vec![
                ReviewedPassageHash {
                    document_id: doc_id(1),
                    passage_content_hash: "p1-hash".to_owned(),
                    agent: BackgroundAgent::WeakProse,
                    prompt_version: "weak-prose@123456789abc".to_owned(),
                    reviewed_at: String::new(),
                },
                ReviewedPassageHash {
                    document_id: doc_id(1),
                    passage_content_hash: "p2-hash".to_owned(),
                    agent: BackgroundAgent::Clarity,
                    prompt_version: "clarity@123456789abc".to_owned(),
                    reviewed_at: String::new(),
                },
            ],
            None,
        )
        .await
        .unwrap();

    drop(store);
    let harness = harness.reopen().await;
    let store = harness.agent_store();
    assert_eq!(store.reviewed_hashes(doc_id(1)).await.unwrap().len(), 2);

    // Pruning with active_passage_hashes drops removed passage hashes.
    store
        .record_reviewed_hashes(doc_id(1), vec![], Some(vec!["p2-hash".to_owned()]))
        .await
        .unwrap();
    let remaining = store.reviewed_hashes(doc_id(1)).await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].passage_content_hash, "p2-hash");

    // Document deletion clears findings, dismissals, and reviewed hashes.
    store.on_documents_deleted(&[doc_id(1)], &[]).await.unwrap();
    assert!(store.reviewed_hashes(doc_id(1)).await.unwrap().is_empty());
}

pub async fn settings_persist_pause_across_reopen<H: AgentHarness>() {
    let harness = H::open().await;
    let store = harness.agent_store();

    assert!(!store.get_settings().await.unwrap().paused);
    let updated = store
        .replace_settings(AgentSettings {
            paused: true,
            conversation_model: Some("gemma4:31b-mlx".to_owned()),
            pause_review_model: Some("gemma4:31b-mlx".to_owned()),
            review_model: Some("muse-glimmer:30b-mlx".to_owned()),
        })
        .await
        .unwrap();
    assert!(updated.paused);

    drop(store);
    let harness = harness.reopen().await;
    let store = harness.agent_store();
    assert_eq!(store.get_settings().await.unwrap(), updated);

    // Export/import preserves settings too.
    let dump = store.export_agent_state().await.unwrap();
    let target = H::open().await;
    target.agent_store().import_agent_state(dump).await.unwrap();
    assert_eq!(target.agent_store().get_settings().await.unwrap(), updated);
}

pub async fn begin_turn_rejects_duplicate_turn_id_and_missing_snapshots<H: AgentHarness>() {
    let harness = H::open().await;
    let store = harness.agent_store();

    store
        .create_thread(NewThread {
            id: thread_id(1),
            document_id: doc_id(1),
            document_title: title("Harbor Scene"),
            finding_id: None,
            pinned_finding: None,
            title: title("Duplicate turn guard"),
        })
        .await
        .unwrap();

    // Missing snapshot without inline content fails before mutating the thread.
    let missing_id = snapshot_id_of(b"snapshot that was never written");
    let missing_wir = sample_what_it_read(&doc_id(1), &missing_id, "scripted");
    let missing_err = store
        .begin_turn(NewTurn {
            id: turn_id(1),
            thread_id: thread_id(1),
            initiator: TurnInitiator::Writer,
            user_message: "Should fail.".to_owned(),
            document_title: None,
            document_snapshot_id: missing_id.clone(),
            draft_snapshot_id: missing_id,
            continued_against_current_draft: false,
            selection: None,
            added_documents: vec![],
            what_it_read: missing_wir,
            prompt_digest: None,
            snapshots: vec![],
        })
        .await;
    assert!(matches!(missing_err, Err(StoreError::NotFound)));
    assert!(!store.get_thread(thread_id(1)).await.unwrap().streaming);
    assert!(
        store
            .list_turns(thread_id(1), PageQuery::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );

    // Inline snapshot content persists and claims ownership atomically in begin_turn.
    let inline_prose = "Lantern oil smelled of cedar smoke.\n";
    let inline_id = snapshot_id_of(inline_prose.as_bytes());
    let wir1 = sample_what_it_read(&doc_id(1), &inline_id, "scripted");
    store
        .begin_turn(NewTurn {
            id: turn_id(1),
            thread_id: thread_id(1),
            initiator: TurnInitiator::Writer,
            user_message: "First pass.".to_owned(),
            document_title: None,
            document_snapshot_id: inline_id.clone(),
            draft_snapshot_id: inline_id.clone(),
            continued_against_current_draft: false,
            selection: None,
            added_documents: vec![],
            what_it_read: wir1.clone(),
            prompt_digest: None,
            snapshots: vec![markdown(inline_prose)],
        })
        .await
        .unwrap();
    assert_eq!(
        store
            .get_snapshot(&inline_id)
            .await
            .unwrap()
            .content
            .as_str(),
        inline_prose
    );

    store
        .finish_turn(TurnCompletion {
            thread_id: thread_id(1),
            turn_id: turn_id(1),
            assistant_reply: "Original reply.".to_owned(),
            status: TurnStatus::Completed,
            error_code: None,
            what_it_read: wir1.clone(),
            prompt_digest: None,
            metrics: None,
            document_snapshot_id: inline_id.clone(),
            draft_snapshot_id: inline_id.clone(),
        })
        .await
        .unwrap();

    // Reusing turn_id(1) returns Conflict::DuplicateTurn and does not persist orphan snapshots or overwrite turn 1.
    let unused_prose = "Unused snapshot from rejected duplicate turn.\n";
    let unused_id = snapshot_id_of(unused_prose.as_bytes());
    let dup_wir = sample_what_it_read(&doc_id(1), &unused_id, "scripted");
    let dup_err = store
        .begin_turn(NewTurn {
            id: turn_id(1),
            thread_id: thread_id(1),
            initiator: TurnInitiator::Writer,
            user_message: "Retry with same turnId.".to_owned(),
            document_title: None,
            document_snapshot_id: unused_id.clone(),
            draft_snapshot_id: unused_id.clone(),
            continued_against_current_draft: false,
            selection: None,
            added_documents: vec![],
            what_it_read: dup_wir,
            prompt_digest: None,
            snapshots: vec![markdown(unused_prose)],
        })
        .await;
    assert!(matches!(
        dup_err,
        Err(StoreError::Conflict(Conflict::DuplicateTurn))
    ));
    assert!(matches!(
        store.get_snapshot(&unused_id).await,
        Err(StoreError::NotFound)
    ));

    // Finishing an already-completed turn also fails rather than overwriting it.
    let finish_dup = store
        .finish_turn(TurnCompletion {
            thread_id: thread_id(1),
            turn_id: turn_id(1),
            assistant_reply: "Corrupted reply.".to_owned(),
            status: TurnStatus::Completed,
            error_code: None,
            what_it_read: wir1,
            prompt_digest: None,
            metrics: None,
            document_snapshot_id: inline_id.clone(),
            draft_snapshot_id: inline_id.clone(),
        })
        .await;
    assert!(matches!(finish_dup, Err(StoreError::NotFound)));

    let turns = store
        .list_turns(thread_id(1), PageQuery::default())
        .await
        .unwrap()
        .items;
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].assistant_reply, "Original reply.");
    assert!(!store.get_thread(thread_id(1)).await.unwrap().streaming);
}
