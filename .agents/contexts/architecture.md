# super-pglite-rs — Architecture Context

## Overview

`super-pglite-rs` (Rust library import `pglite`) embeds PostgreSQL in-process and optionally as a supervised local postmaster across Tier 1 desktop and server targets (`aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-pc-windows-gnu`).

## Layering

1. **Public Rust API (`crates/pglite`)**:
   - `PGlite` / `PGliteOptions`: async runtime-agnostic API (no mandatory Tokio dependency), serialized in-process engine command channel, optional multi-process pool (`multiple-process`), wire-protocol gateway (`socket`), reactive live queries (`LiveQuery`), and logical replication consumer (`replica`).
   - Runtime manager: deterministic fingerprint extraction, cross-process extraction locking, staging/atomic placement, corruption self-repair, lease-protected cleanup.
   - Backup, restore, and migration: consistent offline/snapshot physical backup, validated archive restore, logical export/import (`pg_dump`/`pg_restore`), and PG17-to-PG18 migration workflow.

2. **FFI & Native Linking (`crates/pglite-sys`)**:
   - Exposes `libpglite` entry points and callback registration (`pgl_set_rw_cbs`, `pgl_native_call`, `pgl_native_pump`, `pgl_backend_main`, `ProcessStartupPacket`).
   - Resolves prebuilt compressed/uncompressed artifacts via explicit `PGLITE_LIB_DIR`, target-specific Cargo artifact dependencies (`super-pglite-rs-lib-<target>`), local `native/out`, or integrity-verified GitHub Release fallback.
   - Links static `zlib` (`libz-sys`) and required platform libraries (`ws2_32`, `secur32`, `advapi32` on Windows GNU).

3. **Native Engine (`postgres-pglite` + `native/`)**:
   - Pinned `electric-sql/postgres-pglite` source (upgrading from PG 17.5 `06c837c6` to PG 18.7 `ab4b4ca1`).
   - Minimal, documented patch set in `native/patches/` plus native C trampoline/reset shims (`pglite_native.c`, `pglite_reset.c`, `pglite_static_ext.c`).
   - Native extensions (`pgvector`, `pgcrypto`, and optional feature-gated extensions) compiled via PGXS (or static registration where required on Windows).

## Execution Models

- **In-Process (Default)**: Single backend running inside a dedicated `pglite-engine` OS thread using `pglitec` I/O callbacks and `pgl_native_pump`. Requests serialize via `tx_lock` / command queue. Background/parallel worker processes are disabled (`max_worker_processes=0`).
- **Multi-Process (Optional, `multiple-process`)**: Supervised child `postgres` process with connection pooling, private local connectivity, SCRAM authentication for TCP listeners, and parent-death cleanup.
