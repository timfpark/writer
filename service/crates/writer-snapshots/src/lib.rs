//! Timer-driven and graceful-shutdown automatic workspace snapshot
//! coordination (ADR 0015).
//!
//! No commit message, title, or document content is ever logged.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::{Notify, watch};
use writer_domain::{SnapshotError, SnapshotErrorCode, utc_rfc3339_now};
use writer_storage::{SnapshotTracker, StoreError, WorkspaceStore};

#[derive(Default)]
struct SnapshotState {
    first_mutation_at: Option<Instant>,
    last_mutation_at: Option<Instant>,
    last_error: Option<SnapshotError>,
}

/// Tracks uncommitted workspace mutations for `writer-server`'s automatic
/// snapshot timers (5 min idle, 30 min max interval, unconditional shutdown)
/// and stores `Workspace.lastSnapshotError` in memory until the next
/// successful commit or snapshot (ADR 0015).
#[derive(Default)]
pub struct SnapshotCoordinator {
    state: Mutex<SnapshotState>,
    notify: Notify,
}

impl SnapshotCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a workspace mutation (`create`, `rename`, `place`,
    /// `replace_content`, `replace_language`, `delete`, or `restore`).
    pub fn record_mutation(&self) {
        let now = Instant::now();
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.first_mutation_at.get_or_insert(now);
        guard.last_mutation_at = Some(now);
        drop(guard);
        self.notify.notify_one();
    }

    /// Clears pending timers and `lastSnapshotError` after an explicit commit
    /// or automatic snapshot succeeds.
    pub fn record_commit_succeeded(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.first_mutation_at = None;
        guard.last_mutation_at = None;
        guard.last_error = None;
        drop(guard);
        self.notify.notify_one();
    }

    /// Records a failed background snapshot and resets retry timers to `now`
    /// so subsequent triggers keep retrying without busy-looping.
    pub fn record_snapshot_error(&self, error: SnapshotError) {
        let now = Instant::now();
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.last_error = Some(error);
        guard.first_mutation_at = Some(now);
        guard.last_mutation_at = Some(now);
        drop(guard);
        self.notify.notify_one();
    }

    /// Returns the most recent failed background snapshot, if any.
    pub fn last_error(&self) -> Option<SnapshotError> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.last_error.clone()
    }

    fn next_deadline(&self, idle: Duration, max: Duration) -> Option<Instant> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let first = guard.first_mutation_at?;
        let last = guard.last_mutation_at?;
        let idle_at = (!idle.is_zero()).then(|| last + idle);
        let max_at = (!max.is_zero()).then(|| first + max);
        match (idle_at, max_at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    /// Attempts one automatic snapshot and updates coordinator state and logs.
    pub async fn take_snapshot(&self, store: &Arc<dyn WorkspaceStore>, reason: &'static str) {
        match store.create_snapshot().await {
            Ok(Some(record)) => {
                self.record_commit_succeeded();
                tracing::info!(
                    commit_id = %record.id,
                    reason,
                    words_added = record.stats.words_added,
                    words_removed = record.stats.words_removed,
                    "recorded automatic workspace snapshot"
                );
            }
            Ok(None) => {
                self.record_commit_succeeded();
            }
            Err(StoreError::UnreadableContent { item_ids }) => {
                tracing::warn!(
                    reason,
                    unreadable_count = item_ids.len(),
                    ?item_ids,
                    "automatic snapshot skipped due to unreadable workspace content"
                );
                self.record_snapshot_error(SnapshotError {
                    code: SnapshotErrorCode::UnreadableContent,
                    at: utc_rfc3339_now(),
                    item_ids,
                });
            }
            Err(error) => {
                tracing::warn!(%error, reason, "automatic snapshot failed");
                self.record_snapshot_error(SnapshotError {
                    code: SnapshotErrorCode::InternalError,
                    at: utc_rfc3339_now(),
                    item_ids: Vec::new(),
                });
            }
        }
    }

    /// Runs the timer-driven background snapshot loop until `shutdown` signals
    /// `true`. Setting both `idle` and `max` to zero disables timer-driven
    /// snapshots cleanly.
    pub async fn run_background_loop(
        self: Arc<Self>,
        store: Arc<dyn WorkspaceStore>,
        idle: Duration,
        max: Duration,
        mut shutdown: watch::Receiver<bool>,
    ) {
        if idle.is_zero() && max.is_zero() {
            let _ = shutdown.wait_for(|&stopped| stopped).await;
            return;
        }
        loop {
            if *shutdown.borrow() {
                break;
            }
            match self.next_deadline(idle, max) {
                None => {
                    tokio::select! {
                        () = self.notify.notified() => {}
                        _ = shutdown.changed() => {
                            if *shutdown.borrow() {
                                break;
                            }
                        }
                    }
                }
                Some(deadline) => {
                    let now = Instant::now();
                    if now >= deadline {
                        self.take_snapshot(&store, "timer").await;
                        continue;
                    }
                    let sleep = tokio::time::sleep(deadline - now);
                    tokio::pin!(sleep);
                    tokio::select! {
                        () = &mut sleep => {
                            self.take_snapshot(&store, "timer").await;
                        }
                        () = self.notify.notified() => {}
                        _ = shutdown.changed() => {
                            if *shutdown.borrow() {
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    /// Runs one unconditional automatic snapshot during graceful shutdown
    /// (no-op when unchanged or empty).
    pub async fn run_shutdown_snapshot(&self, store: &Arc<dyn WorkspaceStore>) {
        self.take_snapshot(store, "shutdown").await;
    }
}

impl SnapshotTracker for SnapshotCoordinator {
    fn record_mutation(&self) {
        Self::record_mutation(self);
    }

    fn record_commit_succeeded(&self) {
        Self::record_commit_succeeded(self);
    }

    fn last_error(&self) -> Option<SnapshotError> {
        Self::last_error(self)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use tokio::sync::{Notify, watch};
    use writer_domain::{
        CommitKind, CommitListQuery, ItemId, Language, Markdown, Placement, Title,
    };
    use writer_storage::test_support::FakeWorkspaceStore;
    use writer_storage::{
        Cause, InternalError, Operation, SnapshotTracker, StoreError, WorkspaceStore,
    };

    use super::SnapshotCoordinator;

    fn doc_id(n: u16) -> ItemId {
        ItemId::parse(&format!("a0000000-0000-4000-8000-{n:012}")).unwrap()
    }

    fn seed_doc(store: &FakeWorkspaceStore, n: u16, text: &str) {
        store
            .seed_document(
                doc_id(n),
                Title::parse(format!("Chapter {n}")).unwrap(),
                Placement {
                    parent_id: None,
                    before_id: None,
                },
                Markdown::parse(text).unwrap(),
                Language::default(),
            )
            .unwrap();
    }

    #[tokio::test]
    async fn idle_timer_takes_snapshot_after_mutations_settle() {
        let fake = Arc::new(FakeWorkspaceStore::new());
        seed_doc(&fake, 1, "First draft.\n");

        let fired = Arc::new(Notify::new());
        let fired_hook = Arc::clone(&fired);
        fake.set_hook(
            Operation::CreateSnapshot,
            Arc::new(move || {
                let fired_hook = Arc::clone(&fired_hook);
                Box::pin(async move {
                    fired_hook.notify_one();
                    Ok(())
                })
            }),
        );

        let coordinator = Arc::new(SnapshotCoordinator::new());
        let (stop_tx, stop_rx) = watch::channel(false);
        let loop_task = tokio::spawn(Arc::clone(&coordinator).run_background_loop(
            Arc::clone(&fake) as Arc<dyn WorkspaceStore>,
            Duration::from_millis(40),
            Duration::from_secs(60),
            stop_rx,
        ));

        coordinator.record_mutation();
        tokio::time::timeout(Duration::from_secs(2), fired.notified())
            .await
            .expect("idle timer should trigger create_snapshot");

        let _ = stop_tx.send(true);
        loop_task.await.unwrap();

        let page = fake.list_commits(CommitListQuery::default()).await.unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].kind, CommitKind::Snapshot);
        assert_eq!(coordinator.last_error(), None);
    }

    #[tokio::test]
    async fn max_interval_fires_even_during_continuous_mutations() {
        let fake = Arc::new(FakeWorkspaceStore::new());
        seed_doc(&fake, 1, "Continuous writing.\n");

        let fired = Arc::new(Notify::new());
        let fired_hook = Arc::clone(&fired);
        fake.set_hook(
            Operation::CreateSnapshot,
            Arc::new(move || {
                let fired_hook = Arc::clone(&fired_hook);
                Box::pin(async move {
                    fired_hook.notify_one();
                    Ok(())
                })
            }),
        );

        let coordinator = Arc::new(SnapshotCoordinator::new());
        let (stop_tx, stop_rx) = watch::channel(false);
        // Idle timer is long (5s), max interval is short (60ms).
        let loop_task = tokio::spawn(Arc::clone(&coordinator).run_background_loop(
            Arc::clone(&fake) as Arc<dyn WorkspaceStore>,
            Duration::from_secs(5),
            Duration::from_millis(60),
            stop_rx,
        ));

        // Keep resetting the idle timer every 15ms while waiting for max interval.
        let mutator = {
            let coordinator = Arc::clone(&coordinator);
            let mut stop = stop_tx.subscribe();
            tokio::spawn(async move {
                loop {
                    coordinator.record_mutation();
                    tokio::select! {
                        () = tokio::time::sleep(Duration::from_millis(15)) => {}
                        _ = stop.changed() => break,
                    }
                }
            })
        };

        tokio::time::timeout(Duration::from_secs(2), fired.notified())
            .await
            .expect("max interval should fire despite continuous mutations");

        let _ = stop_tx.send(true);
        mutator.await.unwrap();
        loop_task.await.unwrap();

        assert!(fake.call_count(Operation::CreateSnapshot) >= 1);
        let page = fake.list_commits(CommitListQuery::default()).await.unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].kind, CommitKind::Snapshot);
    }

    #[tokio::test]
    async fn zero_timers_disable_background_snapshots_until_shutdown() {
        let fake = Arc::new(FakeWorkspaceStore::new());
        seed_doc(&fake, 1, "Disabled timers.\n");

        let coordinator = Arc::new(SnapshotCoordinator::new());
        let (stop_tx, stop_rx) = watch::channel(false);
        let loop_task = tokio::spawn(Arc::clone(&coordinator).run_background_loop(
            Arc::clone(&fake) as Arc<dyn WorkspaceStore>,
            Duration::ZERO,
            Duration::ZERO,
            stop_rx,
        ));

        coordinator.record_mutation();
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(fake.call_count(Operation::CreateSnapshot), 0);

        let _ = stop_tx.send(true);
        tokio::time::timeout(Duration::from_secs(1), loop_task)
            .await
            .expect("zero-timer loop should exit promptly on shutdown")
            .unwrap();
        assert_eq!(fake.call_count(Operation::CreateSnapshot), 0);
    }

    #[tokio::test]
    async fn records_unreadable_and_internal_errors_and_clears_on_success() {
        let fake = Arc::new(FakeWorkspaceStore::new());
        seed_doc(&fake, 2, "Unreadable chapter.\n");
        let store: Arc<dyn WorkspaceStore> = fake.clone();
        let coordinator = SnapshotCoordinator::new();

        // UnreadableContent preserves affected item IDs.
        fake.fail_next(
            Operation::CreateSnapshot,
            StoreError::UnreadableContent {
                item_ids: vec![doc_id(2)],
            },
        );
        coordinator.take_snapshot(&store, "timer").await;
        let err = coordinator
            .last_error()
            .expect("unreadable error should be recorded");
        assert_eq!(
            err.code,
            writer_domain::SnapshotErrorCode::UnreadableContent
        );
        assert_eq!(err.item_ids, vec![doc_id(2)]);

        // InternalError clears item_ids and records InternalError code.
        fake.fail_next(
            Operation::CreateSnapshot,
            StoreError::Internal(InternalError {
                operation: Operation::CreateSnapshot,
                id: None,
                cause: Cause::Io(std::io::ErrorKind::PermissionDenied),
            }),
        );
        coordinator.take_snapshot(&store, "timer").await;
        let err = coordinator
            .last_error()
            .expect("internal error should be recorded");
        assert_eq!(err.code, writer_domain::SnapshotErrorCode::InternalError);
        assert!(err.item_ids.is_empty());

        // Subsequent successful snapshot clears last_error.
        coordinator.take_snapshot(&store, "timer").await;
        assert_eq!(coordinator.last_error(), None);
        let page = fake.list_commits(CommitListQuery::default()).await.unwrap();
        assert_eq!(page.items.len(), 1);
    }

    #[tokio::test]
    async fn failed_background_snapshot_retries_on_next_interval_and_clears_error() {
        let fake = Arc::new(FakeWorkspaceStore::new());
        seed_doc(&fake, 3, "Retry prose.\n");

        fake.fail_next(
            Operation::CreateSnapshot,
            StoreError::UnreadableContent {
                item_ids: vec![doc_id(3)],
            },
        );

        let second_attempt = Arc::new(Notify::new());
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let attempts_hook = Arc::clone(&attempts);
        let second_hook = Arc::clone(&second_attempt);
        fake.set_hook(
            Operation::CreateSnapshot,
            Arc::new(move || {
                let n = attempts_hook.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let second_hook = Arc::clone(&second_hook);
                Box::pin(async move {
                    if n >= 1 {
                        second_hook.notify_one();
                    }
                    Ok(())
                })
            }),
        );

        let coordinator = Arc::new(SnapshotCoordinator::new());
        let (stop_tx, stop_rx) = watch::channel(false);
        let loop_task = tokio::spawn(Arc::clone(&coordinator).run_background_loop(
            Arc::clone(&fake) as Arc<dyn WorkspaceStore>,
            Duration::from_millis(25),
            Duration::from_millis(100),
            stop_rx,
        ));

        coordinator.record_mutation();
        tokio::time::timeout(Duration::from_secs(2), second_attempt.notified())
            .await
            .expect("coordinator should retry after a failed snapshot");
        // Allow the second snapshot call to complete and clear last_error.
        tokio::time::sleep(Duration::from_millis(30)).await;

        let _ = stop_tx.send(true);
        loop_task.await.unwrap();

        assert_eq!(coordinator.last_error(), None);
        let page = fake.list_commits(CommitListQuery::default()).await.unwrap();
        assert_eq!(page.items.len(), 1);
    }

    #[tokio::test]
    async fn shutdown_snapshot_records_when_dirty_and_is_noop_when_clean() {
        let fake = Arc::new(FakeWorkspaceStore::new());
        let store: Arc<dyn WorkspaceStore> = fake.clone();
        let coordinator = SnapshotCoordinator::new();

        // Empty workspace -> no snapshot recorded.
        coordinator.run_shutdown_snapshot(&store).await;
        assert_eq!(
            fake.list_commits(CommitListQuery::default())
                .await
                .unwrap()
                .items
                .len(),
            0
        );

        // Dirty workspace -> shutdown snapshot records one snapshot.
        seed_doc(&fake, 4, "Final paragraph before exit.\n");
        coordinator.run_shutdown_snapshot(&store).await;
        let commits = fake
            .list_commits(CommitListQuery::default())
            .await
            .unwrap()
            .items;
        assert_eq!(commits.len(), 1);
        assert_eq!(commits[0].kind, CommitKind::Snapshot);

        // Clean workspace -> second shutdown snapshot is a no-op.
        coordinator.run_shutdown_snapshot(&store).await;
        assert_eq!(
            fake.list_commits(CommitListQuery::default())
                .await
                .unwrap()
                .items
                .len(),
            1
        );

        // SnapshotTracker trait impl forwards record_commit_succeeded and last_error.
        let tracker: &dyn SnapshotTracker = &coordinator;
        coordinator.record_snapshot_error(writer_domain::SnapshotError {
            code: writer_domain::SnapshotErrorCode::InternalError,
            at: "2026-01-01T00:00:00.000Z".to_owned(),
            item_ids: Vec::new(),
        });
        assert!(tracker.last_error().is_some());
        tracker.record_commit_succeeded();
        assert!(tracker.last_error().is_none());
    }
}
