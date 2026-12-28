# Master Implementation Plan — super-pglite-rs v0.3.0

## Objective

Transform `Libryva/super-pglite` (`super-pglite-rs*`, currently `0.2.8` on PG `17.5`) into a production-grade, lightweight, cross-platform embedded PostgreSQL 18 library (`0.3.0`) across all five Tier 1 targets (`aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-pc-windows-gnu`).

## Phase Sequence & Scope

### Phase 0 — Baseline, research and reproducibility (DONE)
- Verify fork vs upstream (`Midwess/pglite-rs` `f1bf157`, fork `release` `dd093bc`).
- Initialize `postgres-pglite` submodule (`06c837c6`) and nested `vector` submodule (`35ab919`).
- Configure `upstream` remote; branch `feat/v0.3.0-production-readiness` from `release`.
- Reproduce Phase 0 baseline behaviors across macOS ARM64, Linux x86_64, and Windows x86_64 (GNU + MSVC).
- Record PostgreSQL 17.5 benchmark baselines on macOS ARM64.
- Audit `REL_18_7-pglite` (`ab4b4ca1`) C diff and patch applicability.

### Phase 1 — Native artifact distribution & Windows/Linux linking (P-01..P-04, P-14, P-15, P-19)
- Unify artifact resolution (`crates/lib-*`, `crates/pglite-sys`, `crates/pglite`) to accept `.zst` and plain payloads.
- Replace unconditional dynamic `-lz` with bundled static zlib (`libz-sys` `static`) so neither Windows GNU nor stock Linux (`zlib1g`-only) fails to link.
- Declare `advapi32` (plus `ws2_32`, `secur32`) in `pglite-sys/build.rs`.
- Switch Windows MSYS2 engine build from `UCRT64` to `MINGW64` so `libpglite.a` targets MSVCRT cleanly without `_ispunct_l` shims; evaluate `gnullvm` separately.
- Pin `target_arch = "x86_64"` on Windows GNU dependency cfg; fail fast with actionable messages on unsupported targets (MSVC, musl, unsupported arches) instead of falling through to 404 curl.
- Support offline builds from Cargo artifact crates; pin expected SHA-256 hashes for GitHub Release fallback.

### Phase 2 — PostgreSQL 18.7 native engine upgrade (P-11, P-18, P-20)
- Update `postgres-pglite` submodule to `REL_18_7-pglite` (`ab4b4ca1`) + nested extension submodules (`vector` `f37c13f6`).
- Port `native/patches/0001..0012` cleanly to PG 18.7; fix PG 18 `ProcessStartupPacket` 4th parameter (`PendingCancelRequest *`) and `pgl_sendConnData` `MyCancelKey` byte-array serialization bug discovered in Phase 0.
- Verify PG 18 features (data checksums default on, AIO behavior in single-user backend, UUIDv7, wire protocol 3.2/3.0 compatibility, GUC compatibility).
- Generate deterministic engine identity metadata (`build_info` / fingerprint derived from source commit, patch hashes, compiler, target, features, PG version).

### Phase 3 — Cross-platform native compatibility
- Fix `EXE_SUFFIX` (`initdb.exe` / `postgres.exe`) across `engine.rs`, `multiple_process`, `pglite-sys/tests/linkage.rs`, and `tests/`.
- Replace `"/dev/null"` freopen with `"NUL"` on Windows.
- Test Unicode paths, spaces in paths, long paths, Windows file locking / AV rename retry, and socket path length guards.
- Verify native clean-room builds + database open/CRUD/close/reopen on all Tier 1 targets.

### Phase 4 — FFI safety and native engine lifecycle (P-07, P-08, P-13)
- Audit all `unsafe` blocks and C entry points; wrap `extern "C"` callbacks with `catch_unwind` + engine poison state; validate pointers/lengths/null returns.
- Replace `CString::new(...).unwrap()` / `to_str().unwrap()` panics with typed errors (`Error::InvalidConfig`, `Error::UnsupportedPlatform`, `Error::UnsupportedDatabaseVersion`, `Error::OwnershipConflict`, `Error::Poisoned`, etc.).
- Eliminate or strictly bound/restore process-global env/CWD mutation (`set_var` / `set_current_dir`).
- Implement explicit `EngineLifecycle` state machine (`Uninitialized` -> `Initializing` -> `Ready` -> `Closing` -> `Closed` | `Poisoned`).
- Audit and test safe reopening (`pgl_native_reset`, memory contexts, GUC/fd/shmem/proc_exit state) — enable only if demonstrably safe under sanitizers/stress, otherwise enforce typed `ReopenUnsupported` + helper/MP guidance.

### Phase 5 — Database durability and crash recovery (P-10, P-14)
- Enable `--data-checksums` by default in `initdb`.
- Verify `fsync=on`, `synchronous_commit=on`, `full_page_writes=on` defaults on running PG 18 instances.
- Implement exclusive filesystem locking / ownership protection on `data_dir` (and clean error on incompatible PG major version).
- Ensure corrupted/incompatible dirs are never silently deleted or reset.
- Add crash-recovery (SIGKILL after commit, during uncommitted tx, during initdb), concurrent ownership, disk-full (`ENOSPC` / quota simulation), and corrupt-fixture tests.

### Phase 6 — Native PostgreSQL extension parity (P-05, P-12)
- Build and verify `pgvector` and `pgcrypto` across all 5 Tier 1 targets including `x86_64-pc-windows-gnu` (evaluating DLL + import lib vs static registration).
- Add Cargo features for `pg_trgm` and `unaccent` (recommended) and verify `plpgsql` + `hstore` / `icu`.
- Add comprehensive pgvector tests (cosine, L2, inner product, HNSW, IVFFlat, recall/accuracy, transactions, persistence) and pgcrypto tests.

### Phase 7 — Cross-platform Diesel & PostgreSQL connectivity (P-06, P-17)
- Extend wire gateway (`socket` / new cross-platform `gateway` module) to support authenticated loopback TCP (`127.0.0.1:0`) on Windows (and Unix optionally) alongside Unix domain sockets on Unix.
- Implement per-instance generated SCRAM-SHA-256 (or MD5/SCRAM) authentication on TCP listeners; never use `trust` auth on TCP; bind loopback only; protect secrets in `Debug`/logs.
- Enforce single-session admission control in in-process gateway mode and coordinate `tx_lock` so direct Rust API calls and gateway queries cannot interleave inside an active transaction.
- Add mandatory integration test suites for **Diesel** (sync), **Diesel Async**, **SQLx**, and **migrations** (including pgvector types) across macOS, Linux, and Windows.
- Document `libpq` / `pq-sys` dependency configuration cleanly for Diesel consumers without imposing `libpq` on direct-API consumers.

### Phase 8 — Runtime extraction and lifecycle management (P-09, P-15)
- Introduce library-managed root/runtime layout (`with_runtime_dir`, backward-compatible `PGLITE_RUNTIME_DIR`).
- Implement cryptographic manifest verification of extracted runtime payloads, cross-process file lock for extraction, unique staging dirs (`pid` + monotonic/random suffix), atomic promotion, interrupted-extraction recovery, and corruption detection + self-repair.
- Add lease/lock-protected runtime cleanup (`cleanup_unused_runtimes`) that never removes active runtimes, unknown files, or permanent data.

### Phase 9 — Optional multi-process execution (P-06, P-07, P-13)
- Keep Unix multi-process reliable; add parent-death protection (`PR_SET_PDEATHSIG` on Linux, kqueue/pipe monitor on macOS) and export verified orphan reaper helper (`reap_orphaned_postmasters`).
- Require explicit SCRAM authentication for TCP `listen_addresses` in multi-process mode.
- Research and implement/validate Windows multi-process using Job Objects (`KILL_ON_JOB_CLOSE`) and authenticated loopback TCP if demonstrably safe, or document contract clearly.

### Phase 10 — Backup, restore, and PG17->PG18 migration (P-10, P-11)
- Physical backup: never rely solely on `CHECKPOINT` + live copy; use clean offline snapshot (or `pg_basebackup` in MP mode) with atomic staging + cryptographic manifest (`PG_VERSION`, engine fingerprint, SHA-256).
- Logical backup/restore: bundle `pg_dump` and `pg_restore` (evaluating size/packaging) or integrated logical export/restore over the gateway, preserving schemas, tables, constraints, indexes, sequences, extensions.
- Restoration safety: verify archive checksum, format, compatibility, available disk space; reject path traversal (`..`), absolute paths, symlinks/hardlinks; restore to empty staging dir; never overwrite active data dir.
- PG17 -> PG18 migration: implement version detector + generic migration workflow + isolated PG17 migration helper/driver design so PG17 and PG18 never share native symbols in-process; verify end-to-end PG17 cluster -> export -> PG18 cluster -> data & pgvector verification.

### Phase 11 — Public Rust APIs & Maintenance (P-12, P-17)
- Additive APIs: `LifecycleState`, `exec_affected() -> u64`, `query_one`, `query_opt`, bounded row streaming (`query_stream`), prepared statement cache, `PGliteOptions` builder + validated GUC options (`shared_buffers`, `work_mem`, `maintenance_work_mem`, `statement_timeout`, etc.), `vacuum`, `analyze`, `checkpoint`, `reindex`, `database_size`, `runtime_dir()`, `engine_info()`, `extension_info()`.

### Phase 12 — Performance & resource optimization (P-16)
- Build `benches/` Criterion + resource harness comparing PG 17.5 baseline vs PG 18.7 vs optimized v0.3.0.
- Measure startup (cold/warm), shutdown, idle/active CPU, RSS memory, throughput, P50/P95/P99 latency, 10k/100k/1M relational, 1k/10k/100k x 384/768/1536 vector (exact, HNSW, IVFFlat + recall), gateway/Diesel overhead, binary/package/runtime size.
- Optimize statement caching, FFI buffer reuse, runtime tar pruning (`strip`, removing unused bloat while keeping required PG18/pg_dump artifacts under crates.io 10 MiB limits or splitting extension/target crates cleanly).

### Phase 13 — Supply-chain security & packaging (P-15, P-18, P-19)
- Pin native source commit, generate deterministic fingerprints, pin expected SHA-256 hashes in build scripts, verify cache hits, validate archives against traversal, preserve all license notices (`THIRD-PARTY-NOTICES.md`), generate build metadata / CycloneDX-style SBOM manifest.

### Phase 14 — Windows MSVC feasibility research
- Reproduce and document `x86_64-pc-windows-msvc` blockers (Meson/MSVC PG18 build vs GNU `.a` cross-ABI linking, CRT mismatch, symbol exports, `libpq` / extension ABI).
- Run a focused POC test (`clang-cl` / MSVC build or DLL shim feasibility) and deliver `.agents/tasks/research/windows-msvc-feasibility.md`.

### Phase 15 — CI/CD & Release Readiness (P-14, P-20)
- Update `.github/workflows/ci.yml`, `release.yml`, `artifacts.yml`: SHA-pin third-party actions, minimal permissions, full 5-target native build + test + downstream clean-room verification + sanitizer/stress scheduled workflow + accurate cache keys including submodule gitlink hash.
- Update `README.md`, `docs/`, rustdoc, `THIRD-PARTY-NOTICES.md`, `CHANGELOG.md`.
- Complete all release candidate verification gates without modifying downstream consumer applications or publishing without explicit owner approval.
