# Architecture Decisions — super-pglite-rs v0.3.0

| ID | Topic | Decision | Rationale |
|---|---|---|---|
| ADR-001 | Library Scope | General-purpose public Rust library (`super-pglite-rs` / `pglite`) | No application-specific schemas or logic in the crate. |
| ADR-002 | Engine Version | Upgrade to PostgreSQL 18 (`REL_18_7-pglite` @ `ab4b4ca1`) | Matches latest PG 18.7 security fixes on official `electric-sql/postgres-pglite` lineage. |
| ADR-003 | Tier 1 Platforms | `aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-pc-windows-gnu` | Full native build, link, runtime, ORM, pgvector, pgcrypto, durability verification. |
| ADR-004 | Static zlib | Bundle static zlib via `libz-sys` (`static` feature) in `super-pglite-rs-sys` | Eliminates `cannot find -lz` on stock Windows GNU and stock Linux systems lacking `zlib1g-dev`. |
| ADR-005 | Windows CRT | Build Windows GNU `libpglite.a` under MSYS2 `MINGW64` (MSVCRT) rather than `UCRT64` | Matches Rust `x86_64-pc-windows-gnu` default MSVCRT ABI, eliminating `_ispunct_l` UCRT import mismatch. |
| ADR-006 | Data Checksums | Enable `--data-checksums` by default during `initdb` | Detects silent storage corruption; required before production data accumulation. |
| ADR-007 | Execution Model | In-process single-backend default; multi-process optional | Minimizes idle CPU/RAM and avoids child process management unless concurrency is needed. |
| ADR-008 | Cross-Platform ORM Gateway | Authenticated loopback TCP gateway (`127.0.0.1:0`, SCRAM-SHA-256) on Windows & optionally Unix alongside Unix sockets | Enables identical Diesel/Diesel-Async/SQLx connectivity in-process on Windows without multi-process or trust auth. |
| ADR-009 | Major Version Upgrade | Verified logical export (`pg_dump` / logical dump) + restore into fresh PG 18 cluster | Only safe cross-version embedded path; PG17 and PG18 static archives cannot coexist in one process. |
| ADR-010 | Runtime Management | Library-owned runtime dir layout, locking, manifest verification, and lease-safe cleanup | Prevents repeated extractions, race corruption, and orphaned temp bloat in consumer apps. |
| ADR-011 | Code Signing & Supply Chain | Application-level signing + verified native artifact SHA-256/manifest integrity initially | Avoids separate commercial cert gating v0.3.0 while pinning hashes and Cargo crate integrity. |
| ADR-012 | Tokio Policy | Keep core `super-pglite-rs` runtime-agnostic (no mandatory Tokio dependency) | Preserves lightweight embedding for `futures`, `smol`, `async-std`, and `tokio` hosts alike. |
