//! Runs both `WorkspaceStore` and `AgentStore` conformance suites against
//! `FilesystemStore`.

use std::sync::Arc;

use tempfile::TempDir;
use writer_storage::agent_conformance::AgentHarness;
use writer_storage::conformance::Harness;
use writer_storage::{AgentStore, WorkspaceStore};
use writer_storage_fs::FilesystemStore;

struct FsHarness {
    dir: TempDir,
    store: FilesystemStore,
}

impl Harness for FsHarness {
    async fn open() -> Self {
        let dir = TempDir::new().unwrap();
        let store = FilesystemStore::open(dir.path().join("data"))
            .await
            .unwrap();
        Self { dir, store }
    }

    fn store(&self) -> Arc<dyn WorkspaceStore> {
        Arc::new(self.store.clone())
    }

    async fn reopen(self) -> Self {
        let Self { dir, store } = self;
        drop(store);
        let store = FilesystemStore::open(dir.path().join("data"))
            .await
            .unwrap();
        Self { dir, store }
    }
}

impl AgentHarness for FsHarness {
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

writer_storage::conformance_tests!(FsHarness);
writer_storage::agent_conformance_tests!(FsHarness);
