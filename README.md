# super-pglite-rs

In-process PostgreSQL for Rust — a production-ready local PostgreSQL for
applications that embed the engine instead of running a server: macOS,
Linux, and Windows.

`super-pglite-rs` embeds the `postgres-pglite` engine in a Rust process. The crate
package is `super-pglite-rs`; the Rust library import is `pglite`.

Repository and issues: https://github.com/Libryva/super-pglite (`release` is
the default, production branch). Engine defects are fixed here, for every
platform the crate ships — macOS, Linux, and Windows are all first-class
targets, verified per platform before a release is cut.

## Install

```bash
cargo add super-pglite-rs
```

Use optional features when needed:

```bash
cargo add super-pglite-rs --features multiple-process,replica
```

## First query

```rust
use pglite::PGlite;

# async fn run() -> Result<(), pglite::Error> {
let db = PGlite::open("./data").await?;

db.exec("CREATE TABLE users (id serial PRIMARY KEY, name text)").await?;

let rows = db
    .query("SELECT id, name FROM users WHERE id > $1", &[&0i32])
    .await?;

let name: &str = rows[0].get(1)?;

db.close().await?;
# Ok(())
# }
```

## Why use it

- Real PostgreSQL SQL, types, MVCC, transactions, and wire-protocol rows.
- No external server in single-process mode.
- Async API that does not require a specific runtime.
- Unix socket URI for SQLx, SeaORM, Diesel, and other Postgres clients.
- Loopback TCP URI with SCRAM-SHA-256 authentication for clients that
  cannot use Unix sockets (Windows, containerized tools, libpq-linked
  ORMs like Diesel).
- Optional multi-process mode for concurrent sessions.
- Optional logical-replication consumer.

## Features

| Feature | Enables |
| --- | --- |
| `socket` | Default feature. Adds `PGlite::unix_uri()` on Unix (implies `tcp-gateway`). |
| `tcp-gateway` | Adds `PGlite::tcp_uri()`: loopback TCP listener with SCRAM-SHA-256 auth. |
| `multiple-process` | Adds `PGlite::open_multi_process()` and `MultiProcessOptions`. |
| `replica` | Adds logical replication types and `Replica::start()`. |
| `pgvector` | Bundled pgvector extension. |
| `pgcrypto` | Bundled pgcrypto extension. |
| `icu` | ICU locale provider. |
| `full` | Enables all optional features. |

## Benchmarks

`cargo bench --features pgvector --bench engine` runs the Criterion micro
benchmarks (point query, cached point query, vector kNN) and prints one-shot
startup/insert/resource figures; the first open in a new process also pays
runtime extraction for the current version.

## Runtime management

The native runtime is extracted once per version into a fingerprinted
directory (system temp dir by default) and shared by every process. Choose
a location with `PGliteOptions::with_runtime_dir` (or `PGLITE_RUNTIME_DIR`),
and manage extracted copies explicitly:

```rust
let valid = pglite::verify_runtime(None)?;          // full manifest verification
let removed = pglite::cleanup_unused_runtimes(None)?; // skips in-use runtimes
```

Extraction is cross-process locked, staged uniquely, promoted atomically,
recorded in a cryptographic manifest, and self-repairs a corrupted runtime
on the next open.

## Query helpers and maintenance

```rust
let affected = db.exec_affected("UPDATE users SET admin = true").await?;
let row = db.query_one("SELECT count(*) FROM users", &[]).await?;
let maybe = db.query_opt("SELECT name FROM users WHERE id = $1", &[&7]).await?;
let mut stream = db.query_stream("SELECT id FROM users", &[]).await?;
while let Some(row) = stream.next() {
    let row = row?;
}
let rows = db.query_cached("SELECT name FROM users WHERE id = $1", &[&7]).await?;
db.set_guc("work_mem", "16MB").await?;
let value = db.get_guc("work_mem").await?;
db.vacuum_analyze().await?;
db.checkpoint().await?;
let stats = db.stats().await?;
```

`query_cached` reuses a bounded cache of named prepared statements
(in-process mode; multi-process sessions bypass it). `set_guc` validates the
parameter against `pg_settings` and rejects unknown or restart-only ones.

## Transactions

```rust
let tx = db.transaction().await?;
tx.exec("INSERT INTO users (name) VALUES ('alice')").await?;
tx.commit().await?;
```

If a transaction is dropped before `commit()` or `rollback()`, it rolls back.

## ORMs

Use the Unix socket URI on Unix:

```rust
let db = pglite::PGlite::open("./data").await?;
let uri = db.unix_uri().await?;

let pool = sqlx::postgres::PgPoolOptions::new()
    .max_connections(1)
    .connect(&uri)
    .await?;
```

In single-process mode, use pool size `1`. Use multi-process mode for real
concurrent ORM connections:

```rust
use pglite::{MultiProcessOptions, PGlite};

let db = PGlite::open_multi_process("./data", MultiProcessOptions::default()).await?;
let uri = db.unix_uri().await?;
```

Where Unix sockets are unavailable (Windows) or the client is libpq-linked
(Diesel via `pq-sys`), use the loopback TCP URI instead:

```rust
let db = pglite::PGlite::open("./data").await?;
let uri = db.tcp_uri().await?; // postgresql://user:<generated>@127.0.0.1:<port>/db
```

The listener binds `127.0.0.1` only, authenticates every connection with
SCRAM-SHA-256 (a random per-gateway password carried in the URI), and admits
one session at a time. In single-process mode use pool size `1`; other
clients wait until the current session disconnects. Diesel's `PgConnection`
links `libpq` (`pq-sys`) at build time, so consumers need libpq available
(e.g. `libpq-dev` on Linux, the PostgreSQL client library on macOS/Windows).

## LISTEN / NOTIFY

```rust
let token = db
    .listen("changes", |payload| {
        println!("payload: {payload}");
    })
    .await?;

db.exec("NOTIFY changes, 'ready'").await?;
db.unlisten_token("changes", token).await?;
```

## Logical replication

```rust
use pglite::{PGlite, Replica, ReplicaConfig, SslMode};

let db = PGlite::open_multi_process("./replica", Default::default()).await?;

let replica = Replica::start(
    db.clone(),
    ReplicaConfig {
        host: "127.0.0.1".into(),
        port: 5432,
        user: "postgres".into(),
        password: "postgres".into(),
        database: "app".into(),
        publication: "app_pub".into(),
        slot_name: "app_slot".into(),
        sslmode: SslMode::Disable,
        ..Default::default()
    }
).await?;
```

## Extension linker flag

When using bundled extensions such as `pgvector`, `pgcrypto`, or `plpgsql`,
export symbols from the host binary:

```rust
// build.rs
fn main() {
    #[cfg(target_os = "macos")]
    println!("cargo:rustc-link-arg=-Wl,-export_dynamic");

    #[cfg(not(target_os = "macos"))]
    println!("cargo:rustc-link-arg=-Wl,--export-dynamic");
}
```

## License

MIT
