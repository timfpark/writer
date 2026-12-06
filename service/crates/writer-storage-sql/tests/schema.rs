//! Verifies the committed SQLite schema snapshot stays in sync with
//! `migrations/sqlite/`. Regenerate after adding a migration with:
//!
//! `UPDATE_SQL_SCHEMA=1 cargo test -p writer-storage-sql --test schema`

use std::fs;
use std::path::PathBuf;

use tempfile::TempDir;
use writer_storage_sql::SqliteStore;

fn snapshot_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("migrations")
        .join("sqlite-schema.sql")
}

#[tokio::test]
async fn sqlite_schema_snapshot_matches_migrations() {
    let dir = TempDir::new().unwrap();
    let store = SqliteStore::open(dir.path().join("schema.db"))
        .await
        .expect("SQLite store opens and applies migrations");
    let actual = store.dump_schema().await.expect("schema dumps cleanly");
    store.close().await;

    let path = snapshot_path();
    if std::env::var_os("UPDATE_SQL_SCHEMA").is_some() {
        fs::write(&path, &actual).expect("writes schema snapshot");
        return;
    }

    let expected = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "cannot read {}: {error}. Run `UPDATE_SQL_SCHEMA=1 cargo test -p writer-storage-sql --test schema`.",
            path.display()
        )
    });
    assert_eq!(
        actual, expected,
        "SQLite schema snapshot is out of date. Run `UPDATE_SQL_SCHEMA=1 cargo test -p writer-storage-sql --test schema`."
    );
}
