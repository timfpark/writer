//! SQLite backend of ADR 0006 and ADR 0014 using SQLx 0.9 with WAL mode,
//! `synchronous = FULL`, foreign keys enabled, forward-only embedded
//! migrations, and `BEGIN IMMEDIATE` serialized write transactions.

mod agent;
mod history;
mod workspace;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sqlx::migrate::{MigrateError, Migrator};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Row, Sqlite, SqlitePool, Transaction};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use writer_domain::utc_rfc3339_now;
use writer_storage::{Operation, StoreError, blob_hash_of};

use crate::serde_dto::{
    StoredAuditOutcome, StoredAuditRecord, StoredErrorCode, bump_rfc3339_micros,
};

/// Default SQLite database filename inside `WRITER_DATA_DIR`.
pub const DATABASE_FILE: &str = "writer.db";

/// Forward-only SQLite migrations embedded at compile time.
pub static MIGRATOR: Migrator = sqlx::migrate!("migrations/sqlite");

/// Maximum pooled connections for WAL readers plus serialized writes.
const MAX_CONNECTIONS: u32 = 4;
/// SQLite busy timeout as defense-in-depth alongside the process lock and
/// in-process write serializer.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Why a SQLite store cannot be opened. Never contains titles, prose, or
/// database error messages that might quote content.
#[derive(Debug)]
pub enum SqlOpenError {
    /// Creating directories or opening the lock file failed.
    Io { path: PathBuf, kind: io::ErrorKind },
    /// Another Writer process holds the database ownership lock.
    Locked { path: PathBuf },
    /// An already-applied migration's checksum differs from the binary's migration.
    MigrationMismatch { path: PathBuf, version: i64 },
    /// The database has a migration version unknown to this binary (newer Writer).
    NewerSchema { path: PathBuf, version: i64 },
    /// The database has not yet applied all migrations required by this binary
    /// and cannot be migrated in read-only mode.
    PendingMigrations { path: PathBuf },
    /// Applying migrations failed for another reason.
    Migration { path: PathBuf },
    /// Connecting, configuring pragmas, or startup recovery failed (code only).
    Database { path: PathBuf, code: Option<String> },
}

impl fmt::Display for SqlOpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, kind } => write!(
                f,
                "cannot create or lock the SQLite database {}: {kind}",
                path.display()
            ),
            Self::Locked { path } => write!(
                f,
                "another Writer process is using the SQLite database {}",
                path.display()
            ),
            Self::MigrationMismatch { path, version } => write!(
                f,
                "SQLite database {} has a checksum mismatch for applied migration {version}; restore a backup or use the matching Writer build",
                path.display()
            ),
            Self::NewerSchema { path, version } => write!(
                f,
                "SQLite database {} was migrated to schema version {version}, which this version of Writer cannot read",
                path.display()
            ),
            Self::PendingMigrations { path } => write!(
                f,
                "SQLite database {} has pending migrations; start Writer once to migrate it or use the matching Writer build before copying",
                path.display()
            ),
            Self::Migration { path } => {
                write!(f, "cannot apply SQLite migrations to {}", path.display())
            }
            Self::Database {
                path,
                code: Some(code),
            } => write!(
                f,
                "cannot open SQLite database {} (database error code {code})",
                path.display()
            ),
            Self::Database { path, code: None } => {
                write!(f, "cannot open SQLite database {}", path.display())
            }
        }
    }
}

impl std::error::Error for SqlOpenError {}

/// The SQLite storage backend implementing both `WorkspaceStore` and
/// `AgentStore`. Cloning shares one connection pool and ownership lock; the
/// lock stays held until the last clone drops.
#[derive(Clone)]
pub struct SqliteStore {
    pub(crate) pool: SqlitePool,
    write_lock: Arc<AsyncMutex<()>>,
    last_ts: Arc<Mutex<String>>,
    path: Arc<PathBuf>,
    pub(crate) read_only: bool,
    _lock: Arc<Option<File>>,
}

/// Holds both the in-process write serializer lock and an active SQLite
/// `BEGIN IMMEDIATE` transaction.
pub(crate) struct WriteTx {
    tx: Transaction<'static, Sqlite>,
    _guard: OwnedMutexGuard<()>,
}

impl WriteTx {
    pub(crate) async fn commit(self, op: Operation, id: Option<&str>) -> Result<(), StoreError> {
        self.tx
            .commit()
            .await
            .map_err(|error| db_err(op, id, &error))
    }
}

impl Deref for WriteTx {
    type Target = Transaction<'static, Sqlite>;

    fn deref(&self) -> &Self::Target {
        &self.tx
    }
}

impl DerefMut for WriteTx {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.tx
    }
}

pub(crate) fn db_err(operation: Operation, id: Option<&str>, error: &sqlx::Error) -> StoreError {
    let code = error_code_only(error);
    StoreError::database(operation, id, code)
}

fn error_code_only(error: &sqlx::Error) -> Option<String> {
    match error {
        sqlx::Error::Database(db) => db.code().map(|c| c.into_owned()),
        _ => None,
    }
}

fn lock_path_for(db_path: &Path) -> PathBuf {
    let mut os: OsString = db_path.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

impl SqliteStore {
    /// Opens or creates the SQLite database at `db_path`, acquires its
    /// exclusive advisory lock, enables WAL mode with `synchronous = FULL`
    /// and foreign keys, applies embedded forward-only migrations, and
    /// recovers any orphaned streaming turns.
    pub async fn open(db_path: impl Into<PathBuf>) -> Result<Self, SqlOpenError> {
        Self::open_with_migrator(db_path, &MIGRATOR).await
    }

    /// Opens the database using a caller-supplied [`Migrator`], enabling tests
    /// to verify that editing an applied migration causes open to fail.
    pub async fn open_with_migrator(
        db_path: impl Into<PathBuf>,
        migrator: &Migrator,
    ) -> Result<Self, SqlOpenError> {
        let path = db_path.into();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|error| SqlOpenError::Io {
                path: path.clone(),
                kind: error.kind(),
            })?;
        }

        let lock_path = lock_path_for(&path);
        let lock_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|error| SqlOpenError::Io {
                path: lock_path.clone(),
                kind: error.kind(),
            })?;
        match lock_file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(SqlOpenError::Locked { path });
            }
            Err(TryLockError::Error(error)) => {
                return Err(SqlOpenError::Io {
                    path: lock_path,
                    kind: error.kind(),
                });
            }
        }

        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Full)
            .foreign_keys(true)
            .busy_timeout(BUSY_TIMEOUT);

        let pool = SqlitePoolOptions::new()
            .max_connections(MAX_CONNECTIONS)
            .connect_with(options)
            .await
            .map_err(|error| SqlOpenError::Database {
                path: path.clone(),
                code: error_code_only(&error),
            })?;

        if let Err(error) = migrator.run(&pool).await {
            pool.close().await;
            return Err(match error {
                MigrateError::VersionMismatch(version) => {
                    SqlOpenError::MigrationMismatch { path, version }
                }
                MigrateError::VersionMissing(version) => {
                    SqlOpenError::NewerSchema { path, version }
                }
                _ => SqlOpenError::Migration { path },
            });
        }

        let last_ts = recover_on_startup(&pool, &path).await?;

        Ok(Self {
            pool,
            write_lock: Arc::new(AsyncMutex::new(())),
            last_ts: Arc::new(Mutex::new(last_ts)),
            path: Arc::new(path),
            read_only: false,
            _lock: Arc::new(Some(lock_file)),
        })
    }

    /// Opens an existing SQLite database strictly read-only without running
    /// migrations or startup recovery. Used by the `copy` command so the
    /// source database is never modified.
    pub async fn open_read_only(db_path: impl Into<PathBuf>) -> Result<Self, SqlOpenError> {
        Self::open_read_only_with_migrator(db_path, &MIGRATOR).await
    }

    /// Opens an existing SQLite database strictly read-only and verifies its
    /// applied migrations against `migrator` without applying any pending
    /// migrations or modifying the database.
    pub async fn open_read_only_with_migrator(
        db_path: impl Into<PathBuf>,
        migrator: &Migrator,
    ) -> Result<Self, SqlOpenError> {
        let path = db_path.into();
        if !path.is_file() {
            return Err(SqlOpenError::Io {
                path,
                kind: io::ErrorKind::NotFound,
            });
        }

        let lock_path = lock_path_for(&path);
        let lock_file = if lock_path.is_file() {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&lock_path)
                .map_err(|error| SqlOpenError::Io {
                    path: lock_path.clone(),
                    kind: error.kind(),
                })?;
            match file.try_lock() {
                Ok(()) => Some(file),
                Err(TryLockError::WouldBlock) => {
                    return Err(SqlOpenError::Locked { path });
                }
                Err(TryLockError::Error(error)) => {
                    return Err(SqlOpenError::Io {
                        path: lock_path,
                        kind: error.kind(),
                    });
                }
            }
        } else {
            None
        };

        let mut wal_os: OsString = path.as_os_str().to_os_string();
        wal_os.push("-wal");
        let wal_exists = PathBuf::from(wal_os).exists();

        // When no `-wal` file is present (cleanly closed DB under our advisory
        // lock), `immutable(true)` prevents SQLite from creating empty `-wal`
        // or `-shm` sidecar files in the source directory. When a `-wal` file
        // exists from an unclean stop, keep `immutable(false)` so SQLite reads
        // committed WAL frames without modifying `writer.db` or `writer.db-wal`.
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(false)
            .read_only(true)
            .immutable(!wal_exists)
            .busy_timeout(BUSY_TIMEOUT);

        let pool = SqlitePoolOptions::new()
            .max_connections(MAX_CONNECTIONS)
            .connect_with(options)
            .await
            .map_err(|error| SqlOpenError::Database {
                path: path.clone(),
                code: error_code_only(&error),
            })?;

        if let Err(error) = verify_migrations_read_only(&pool, &path, migrator).await {
            pool.close().await;
            return Err(error);
        }

        Ok(Self {
            pool,
            write_lock: Arc::new(AsyncMutex::new(())),
            last_ts: Arc::new(Mutex::new(String::new())),
            path: Arc::new(path),
            read_only: true,
            _lock: Arc::new(lock_file),
        })
    }

    /// The path to the SQLite database file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The SQLite database file path inside `data_dir` (`<data_dir>/writer.db`).
    pub fn database_path(data_dir: &Path) -> PathBuf {
        data_dir.join(DATABASE_FILE)
    }

    /// Returns `true` when `data_dir` contains a SQLite database file suitable
    /// as a `copy` source.
    pub fn source_exists(data_dir: &Path) -> bool {
        Self::database_path(data_dir).is_file()
    }

    /// Returns `true` when the SQLite database path inside `data_dir` already
    /// exists.
    pub fn destination_exists(data_dir: &Path) -> bool {
        Self::database_path(data_dir).exists()
    }

    /// Removes the SQLite database and its `-wal`, `-shm`, and `.lock` sidecars
    /// inside `data_dir` created during a failed `copy` operation, and removes
    /// `data_dir` itself if it did not exist beforehand and is now empty.
    pub fn cleanup_partial_destination(data_dir: &Path, dir_existed: bool) -> io::Result<()> {
        let db_path = Self::database_path(data_dir);
        for suffix in ["", "-wal", "-shm", ".lock"] {
            let mut os = db_path.as_os_str().to_os_string();
            os.push(suffix);
            match fs::remove_file(PathBuf::from(os)) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        if !dir_existed {
            let _ = fs::remove_dir(data_dir);
        }
        Ok(())
    }

    /// Closes the SQLite connection pool cleanly.
    pub async fn close(&self) {
        self.pool.close().await;
    }

    /// Returns a deterministic DDL snapshot of all user tables and indexes
    /// from `sqlite_master`, used by the committed schema snapshot test.
    pub async fn dump_schema(&self) -> Result<String, StoreError> {
        let rows = sqlx::query(
            "SELECT sql
             FROM sqlite_master
             WHERE sql IS NOT NULL
               AND name NOT LIKE 'sqlite_%'
               AND name != '_sqlx_migrations'
             ORDER BY
               CASE type
                 WHEN 'table' THEN 0
                 WHEN 'index' THEN 1
                 WHEN 'trigger' THEN 2
                 WHEN 'view' THEN 3
                 ELSE 4
               END,
               name ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|error| db_err(Operation::Workspace, None, &error))?;

        let mut out = String::from(
            "-- Generated from migrations/sqlite/. Regenerate with UPDATE_SQL_SCHEMA=1 cargo test -p writer-storage-sql --test schema.\n\n",
        );
        for (idx, row) in rows.iter().enumerate() {
            let sql: String = row
                .try_get("sql")
                .map_err(|error| db_err(Operation::Workspace, None, &error))?;
            if idx > 0 {
                out.push('\n');
            }
            out.push_str(sql.trim());
            out.push_str(";\n");
        }
        Ok(out)
    }

    pub(crate) async fn begin_write(
        &self,
        op: Operation,
        id: Option<&str>,
    ) -> Result<WriteTx, StoreError> {
        let guard = self.write_lock.clone().lock_owned().await;
        let tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|error| db_err(op, id, &error))?;
        Ok(WriteTx { tx, _guard: guard })
    }

    pub(crate) fn next_timestamp(&self) -> String {
        let mut guard = self
            .last_ts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = utc_rfc3339_now();
        if now > *guard {
            *guard = now.clone();
            return now;
        }
        let bumped = bump_rfc3339_micros(&guard);
        *guard = bumped.clone();
        bumped
    }

    pub(crate) fn observe_timestamp(&self, ts: &str) {
        let mut guard = self
            .last_ts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if ts > guard.as_str() {
            *guard = ts.to_owned();
        }
    }
}

/// Verifies that `_sqlx_migrations` matches `migrator` without applying any
/// pending migrations or mutating the database.
async fn verify_migrations_read_only(
    pool: &SqlitePool,
    path: &Path,
    migrator: &Migrator,
) -> Result<(), SqlOpenError> {
    let map_err = |error: sqlx::Error| SqlOpenError::Database {
        path: path.to_owned(),
        code: error_code_only(&error),
    };

    let has_table: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
    )
    .fetch_optional(pool)
    .await
    .map_err(map_err)?;
    if has_table.is_none() {
        return Err(SqlOpenError::PendingMigrations {
            path: path.to_owned(),
        });
    }

    let rows = sqlx::query(
        "SELECT version, checksum, success
         FROM _sqlx_migrations
         ORDER BY version ASC",
    )
    .fetch_all(pool)
    .await
    .map_err(map_err)?;

    let mut applied = BTreeSet::new();
    for row in rows {
        let version: i64 = row.try_get("version").map_err(map_err)?;
        let checksum: Vec<u8> = row.try_get("checksum").map_err(map_err)?;
        let success: bool = row.try_get("success").map_err(map_err)?;
        if !success {
            return Err(SqlOpenError::Migration {
                path: path.to_owned(),
            });
        }
        let expected = migrator
            .iter()
            .find(|m| !m.migration_type.is_down_migration() && m.version == version)
            .ok_or_else(|| SqlOpenError::NewerSchema {
                path: path.to_owned(),
                version,
            })?;
        if checksum.as_slice() != expected.checksum.as_ref() {
            return Err(SqlOpenError::MigrationMismatch {
                path: path.to_owned(),
                version,
            });
        }
        applied.insert(version);
    }

    for migration in migrator.iter() {
        if !migration.migration_type.is_down_migration() && !applied.contains(&migration.version) {
            return Err(SqlOpenError::PendingMigrations {
                path: path.to_owned(),
            });
        }
    }

    Ok(())
}

/// Recovers any turns left in `streaming` after an abrupt stop and computes
/// the highest stored timestamp so subsequent writes stay strictly monotonic.
async fn recover_on_startup(pool: &SqlitePool, path: &Path) -> Result<String, SqlOpenError> {
    let map_err = |error: sqlx::Error| SqlOpenError::Database {
        path: path.to_owned(),
        code: error_code_only(&error),
    };

    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(map_err)?;

    // Backfill full 64-hex `blob_hash` for any working documents created before
    // migration `0002_history.sql` (ADR 0015).
    let missing_hashes = sqlx::query("SELECT item_id, markdown FROM contents WHERE blob_hash = ''")
        .fetch_all(&mut *tx)
        .await
        .map_err(map_err)?;
    for row in missing_hashes {
        let item_id: String = row.try_get("item_id").map_err(map_err)?;
        let markdown: String = row.try_get("markdown").map_err(map_err)?;
        let hash = blob_hash_of(markdown.as_bytes());
        sqlx::query("UPDATE contents SET blob_hash = ? WHERE item_id = ?")
            .bind(hash.as_str())
            .bind(&item_id)
            .execute(&mut *tx)
            .await
            .map_err(map_err)?;
    }

    let orphaned = sqlx::query(
        "SELECT turn_id, audit_json
         FROM agent_turns
         WHERE status = 'streaming'",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(map_err)?;

    let now = utc_rfc3339_now();
    let recovered = orphaned.len();
    for row in orphaned {
        let turn_id: String = row.try_get("turn_id").map_err(map_err)?;
        let audit_json: String = row.try_get("audit_json").map_err(map_err)?;
        let updated_audit =
            if let Ok(mut parsed) = serde_json::from_str::<StoredAuditRecord>(&audit_json) {
                parsed.outcome = StoredAuditOutcome::Failed;
                parsed.error_code = Some(StoredErrorCode::InternalError);
                parsed.completed_at = Some(now.clone());
                serde_json::to_string(&parsed).unwrap_or(audit_json)
            } else {
                audit_json
            };
        sqlx::query(
            "UPDATE agent_turns
             SET status = 'failed',
                 error_code = 'internalError',
                 completed_at = ?,
                 audit_json = ?
             WHERE turn_id = ?",
        )
        .bind(&now)
        .bind(&updated_audit)
        .bind(&turn_id)
        .execute(&mut *tx)
        .await
        .map_err(map_err)?;
    }

    sqlx::query("UPDATE agent_threads SET streaming = 0 WHERE streaming != 0")
        .execute(&mut *tx)
        .await
        .map_err(map_err)?;

    if recovered > 0 {
        tracing::warn!(
            recovered_turns = recovered,
            "recovered orphaned streaming turns to failed on startup"
        );
    }

    let max_ts: Option<String> = sqlx::query_scalar(
        "SELECT MAX(ts) FROM (
            SELECT MAX(created_at) AS ts FROM agent_snapshots
            UNION ALL SELECT MAX(last_activity_at) FROM agent_threads
            UNION ALL SELECT MAX(created_at) FROM agent_findings
            UNION ALL SELECT MAX(extracted_at) FROM agent_artifact_slices
            UNION ALL SELECT MAX(edited_at) FROM agent_artifact_overrides
            UNION ALL SELECT MAX(deleted_at) FROM agent_artifact_suppressions
            UNION ALL SELECT MAX(updated_at) FROM agent_open_thread_states
        )",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(map_err)?;

    tx.commit().await.map_err(map_err)?;

    Ok(max_ts.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use sqlx::Row;
    use tempfile::TempDir;

    use super::{DATABASE_FILE, SqliteStore};

    #[tokio::test]
    async fn connection_pragmas_enforce_wal_full_sync_and_foreign_keys() {
        let dir = TempDir::new().unwrap();
        let store = SqliteStore::open(dir.path().join(DATABASE_FILE))
            .await
            .unwrap();

        let journal_mode: String = sqlx::query("PRAGMA journal_mode")
            .fetch_one(&store.pool)
            .await
            .unwrap()
            .get(0);
        let synchronous: i64 = sqlx::query("PRAGMA synchronous")
            .fetch_one(&store.pool)
            .await
            .unwrap()
            .get(0);
        let foreign_keys: i64 = sqlx::query("PRAGMA foreign_keys")
            .fetch_one(&store.pool)
            .await
            .unwrap()
            .get(0);

        assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
        // SQLite PRAGMA synchronous: 2 == FULL.
        assert_eq!(synchronous, 2);
        assert_eq!(foreign_keys, 1);

        store.close().await;
    }

    #[tokio::test]
    async fn copy_existence_and_partial_destination_cleanup_remove_db_and_sidecars() {
        let dir = TempDir::new().unwrap();
        let fresh = dir.path().join("fresh");
        assert!(!SqliteStore::source_exists(&fresh));
        assert!(!SqliteStore::destination_exists(&fresh));

        let store = SqliteStore::open(SqliteStore::database_path(&fresh))
            .await
            .unwrap();
        assert!(SqliteStore::source_exists(&fresh));
        assert!(SqliteStore::destination_exists(&fresh));
        store.close().await;

        // Also seed synthetic `-wal` and `-shm` sidecars to ensure cleanup removes all of them.
        std::fs::write(fresh.join("writer.db-wal"), b"wal").unwrap();
        std::fs::write(fresh.join("writer.db-shm"), b"shm").unwrap();
        assert!(fresh.join("writer.db.lock").is_file());

        SqliteStore::cleanup_partial_destination(&fresh, false).unwrap();
        assert!(!fresh.exists());

        // Pre-existing directory keeps unrelated sibling files intact.
        let existing = dir.path().join("existing");
        std::fs::create_dir_all(&existing).unwrap();
        std::fs::write(existing.join("keep.txt"), "keep").unwrap();
        let store = SqliteStore::open(SqliteStore::database_path(&existing))
            .await
            .unwrap();
        store.close().await;

        SqliteStore::cleanup_partial_destination(&existing, true).unwrap();
        assert!(existing.is_dir());
        assert!(!SqliteStore::destination_exists(&existing));
        assert!(!existing.join("writer.db.lock").exists());
        assert_eq!(
            std::fs::read_to_string(existing.join("keep.txt")).unwrap(),
            "keep"
        );
    }
}
