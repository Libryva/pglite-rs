//! In-process PostgreSQL for Rust — embedded like SQLite, full Postgres SQL,
//! async on any runtime.
//!
//! Built on [postgres-pglite](https://github.com/electric-sql/postgres-pglite),
//! a single-process PostgreSQL fork, compiled natively and linked straight into
//! your binary. No server, no Docker, no install step. Because it runs as one
//! in-process backend with background and parallel workers disabled, its memory
//! footprint is a small fraction of a standalone PostgreSQL server.
//!
//! The package is named `super-pglite-rs`; the library imports as `pglite`:
//!
//! ```no_run
//! use pglite::PGlite;
//!
//! # async fn demo() -> Result<(), pglite::Error> {
//! let db = PGlite::open("./mydata").await?;
//! db.exec("CREATE TABLE users (id serial PRIMARY KEY, name text)").await?;
//!
//! let rows = db.query("SELECT id, name FROM users WHERE id > $1", &[&0i32]).await?;
//! let name: &str = rows[0].get(1)?;
//!
//! let tx = db.transaction().await?;
//! tx.exec("INSERT INTO users (name) VALUES ('alice')").await?;
//! tx.commit().await?;
//!
//! db.close().await?;
//! # Ok(())
//! # }
//! ```
//!
//! Runtime-agnostic: futures work on tokio, smol, async-std, or plain
//! `futures::executor::block_on`. See the README for Cargo features
//! (`pgvector`, `pgcrypto`, `icu`, `multiple-process`, `socket`,
//! `tcp-gateway`, `replica`) and ORM integration over a unix socket or a
//! loopback TCP socket with SCRAM authentication.

#[cfg(all(windows, feature = "multiple-process"))]
compile_error!("the `multiple-process` feature is unix-only (child postmaster over unix sockets)");

mod api;
mod backup;
mod db;
mod engine;
mod error;
#[cfg(any(all(unix, feature = "socket"), feature = "tcp-gateway"))]
mod gateway;
mod live;
mod migration;
#[cfg(feature = "multiple-process")]
mod multiple_process;
mod orphan;
mod random;
#[cfg(feature = "replica")]
mod replica;
mod row;
mod runtime;
#[cfg(all(unix, feature = "socket"))]
mod socket;
mod transaction;

pub use api::{DatabaseStats, RowStream};
pub use backup::{
    physical_backup, physical_restore, read_backup_manifest, verify_backup, BackupManifest,
    ManifestEntry,
};
pub use db::{LocaleProvider, PGlite, PGliteOptions};
pub use engine::EngineState;
pub use error::Error;
pub use live::LiveQuery;
pub use migration::{
    logical_export, logical_restore, migrate_pg17_to_18, MigrationOptions, MigrationReport,
};
#[cfg(feature = "multiple-process")]
pub use multiple_process::MultiProcessOptions;
pub use orphan::reap_orphaned_postmasters;
pub use postgres_types::{FromSql, ToSql};
#[cfg(feature = "replica")]
pub use replica::{
    CommittedTransaction, Lsn, Replica, ReplicaConfig, RowChange, SslMode, DDL_SIGNAL_PREFIX,
};
pub use row::{Column, Row};
pub use runtime::{cleanup_unused_runtimes, verify_runtime};
pub use transaction::Transaction;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineIdentity {
    pub crate_version: &'static str,
    pub pg_version: &'static str,
    pub pg_major: &'static str,
    pub pg_source_commit: &'static str,
    pub engine_tag: &'static str,
    pub native_patch_digest: &'static str,
    pub target: &'static str,
    pub features: &'static str,
    pub artifact_fingerprint: &'static str,
}

pub fn engine_identity() -> EngineIdentity {
    EngineIdentity {
        crate_version: env!("CARGO_PKG_VERSION"),
        pg_version: env!("PGLITE_PG_VERSION"),
        pg_major: env!("PGLITE_PG_MAJOR"),
        pg_source_commit: env!("PGLITE_PG_SOURCE_COMMIT"),
        engine_tag: env!("PGLITE_ENGINE_TAG"),
        native_patch_digest: env!("PGLITE_NATIVE_PATCH_DIGEST"),
        target: env!("PGLITE_ENGINE_TARGET"),
        features: env!("PGLITE_ENGINE_FEATURES"),
        artifact_fingerprint: env!("PGLITE_ARTIFACT_FINGERPRINT"),
    }
}

pub(crate) static RUNTIME_TAR: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/pglite-runtime.tar"));
