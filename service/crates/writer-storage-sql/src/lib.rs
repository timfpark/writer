//! SQL storage backends for the Writer service (ADR 0006 and ADR 0014).
//!
//! Each dialect lives behind its own Cargo feature with forward-only
//! migrations embedded through `sqlx::migrate!`. Nothing here exposes axum,
//! Tower, or utoipa types, and errors and logs never carry titles, prose,
//! paths inside the workspace, or database error messages.

mod serde_dto;
#[cfg(feature = "sqlite")]
pub mod sqlite;

#[cfg(feature = "sqlite")]
pub use sqlite::{DATABASE_FILE, SqlOpenError, SqliteStore};
