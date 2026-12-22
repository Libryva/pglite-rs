# PostgreSQL 18 Native Engine Upgrade Research & Migration Record

Date: 2026-12-15
Target Release: `super-pglite-rs` `0.3.0`
Branch: `feat/v0.3.0-production-readiness`

## 1. Native Source Lineage & Pinned Commits

- Upstream repository remote: `upstream` (`Midwess/pglite-rs`), `postgres-pglite` submodule (`electric-sql/postgres-pglite`).
- Selected PG 18 tag/branch: `origin/REL_18_7-pglite`, pinned at exact commit `ab4b4ca19bf9a6f234f4200fd8593dcca4b964c5` (`PostgreSQL 18.7`).
- Rationale: Preserves official PGlite single-backend virtual wire (`pglitec`), initdb bootstrapping, and PG 18 security fixes without pinning a floating branch.
- Nested extension submodule (`pglite/other_extensions/vector`): `v0.8.7` (`f37c13f68b57...`).

## 2. Native Patch Audit (`native/patches/0001..0017`)

All patches apply cleanly in order to clean `ab4b4ca19bf9a6f234f4200fd8593dcca4b964c5`:

| Patch | Action in PG 18.7 | Technical Purpose |
|---|---|---|
| `0001-export-process-startup-packet-native.patch` | Ported (`backend_startup.c`) | Exports ABI-safe `pgl_process_startup_packet` wrapper so `pgl_native.c` completes startup handshake without calling internal static helpers directly. |
| `0002-shmem-reset-native.patch` | Ported (`shmem.c`) | Resets shared-memory globals cleanly during PGlite lifecycle teardown/reinit analysis. |
| `0003-static-fd-reset-native.patch` | Kept clean (`xlog.c`) | Resets static WAL file descriptor state to prevent dangling descriptor reuse across shutdown boundaries. |
| `0004-recv-send-null-guard-native.patch` | Kept clean (`pglitec.c`) | Guards `pgl_recv`/`pgl_send` against null callbacks before/after transport wiring. |
| `0005-runtime-gate-checkpoint-skips-native.patch` | Ported (`xlog.c`) | Routes PGlite-specific checkpoint skips only when in-process PGlite is active (`is_pglite_active`), keeping multi-process postmaster durability untouched. |
| `0006-win32-compat-native.patch` | Ported (`pglitec.c` + header hooks) | Cross-platform Win32/Unix compatibility shims including `pgl_register_static_ext` / `pgl_ext_dlopen` / `pgl_ext_dlsym` / `pgl_ext_dlclose` (table capacity 16). |
| `0007-win32-socket-pgl-route-native.patch` | Kept clean (`win32_port.h`) | Prevents socket macro conflicts cleanly under PGlite builds on Win32. |
| `0008-win32-system-decl-native.patch` | Kept clean (`system.c`) | Resolves `#undef system`/`popen` macro collisions in `src/port/system.c`. |
| `0009-win32-allow-admin-pglite-native.patch` | Kept clean (`main.c`) | Allows elevated Windows tokens when running embedded PGlite binaries under developer/CI contexts. |
| `0010-win32-fake-socket-events-native.patch` | Ported (`latch.c` -> `waiteventset.c`) | PG 18 moved wait event handling into `waiteventset.c`; adapts Win32 `WaitEventAdjustWin32` for PGlite's virtual socket FDs. |
| `0011-win32-static-ext-dlopen-native.patch` | Kept clean (`win32dlopen.c`) | Hooks `dlopen`/`dlsym`/`dlclose` on Win32 for static extension lookup. |
| `0012-win32-pglite-setjmp-native.patch` | Ported (`c.h`) | Maps `sigsetjmp`/`setjmp` through PGlite hooks in `c.h` for safe Win32 builds. |
| `0013-win32-msvcrt-ispunct-l.patch` | Kept clean (`win32_port.h`) | Maps `ispunct_l(c, loc)` to `_isctype_l((c), 0x0010, (loc))` so `MINGW64` compiles never reference missing `__imp__ispunct_l` in `WinLibs` `libmsvcrt.a`. |
| `0014-pg18-sendconndata-cancel-key.patch` | **NEW** (`postgres.c`) | Fixes upstream `REL_18_7-pglite` bug in `pgl_sendConnData()` casting pointer `MyCancelKey` to `int32`; writes variable-length cancel key using `MyCancelKeyLength` + `pq_sendbytes`. |
| `0015-pg18-aio-worker-inprocess-sync.patch` | **NEW** (`method_worker.c`) | PG 18 defaults to `io_method = worker`, which would queue async I/O onto nonexistent worker children when `IsUnderPostmaster = true`. Forces `pgaio_worker_needs_synchronous_execution()` -> `true` when `is_pglite_active != 0`. |
| `0016-cross-platform-static-ext-dfmgr.patch` | **NEW** (`dfmgr.c`) | Routes `internal_load_library`, `load_external_function`, and `lookup_external_function` through `pgl_ext_dlopen`/`pgl_ext_dlsym` across all platforms so static extensions work without `-Wl,-export_dynamic`. |
| `0017-pg18-postgresmain-unshadow-globals.patch` | **NEW** (`postgres.c`) | Fixes upstream `REL_18_7-pglite` regression in `PostgresMain()` (lines 5051–5053) where local `volatile bool send_ready_for_query` shadowed file-scope globals read by `PostgresMainLoopOnce()`, which hung every new multi-process connection waiting for `ReadyForQuery`. |

## 3. PostgreSQL 18 Engine Architecture Changes

1. **AIO Compatibility (`io_method=sync`)**: Both C guard (`0015`) and Rust `-c io_method=sync` GUC (`Engine::boot`) ensure in-process mode never stalls waiting on AIO worker processes, verified via `SHOW io_method` in `tests/pg18_engine.rs`.
2. **Data Checksums (`data_checksums = on`)**: Verified active (`SHOW data_checksums` -> `on` in `tests/pg18_engine.rs`). Explicit `--data-checksums` enforcement during `initdb` and legacy cluster validation are hardened further in Phase 5.
3. **Native `uuidv7()`**: Verified operational without extensions in `tests/pg18_engine.rs`.
4. **Static `plpgsql` Registration**: Compiled into `libpglite.a` via `native/pglite_static_ext.c` + `native/build-libpglite.sh` with renamed entry points (`pgl_plpgsql_Pg_magic_func`, `pgl_plpgsql_PG_init`, `-DBUILDING_DLL` on Win) to prevent symbol collisions when Phase 6 adds static `pgvector`/`pgcrypto`. On macOS ARM64, downstream consumers link and execute `DO $$ ... $$` with zero `-Wl,-export_dynamic` flags.
5. **Windows MinGW `ar -M` Fix**: `C:\msys64\mingw64\bin\ar.exe` is a native Win32 binary and does not translate MSYS POSIX `/c/...` paths piped via `stdin`. Updated `native/build-libpglite.sh` to emit relative `../static_plpgsql/*.o` paths (consistent with `../pglitec.o`) and convert external archive paths via `cygpath -m` when present.
6. **Cluster Major-Version Guard**: `Engine::validate_data_dir_version` checks `PG_VERSION` against `"18"` before booting native PostgreSQL or `initdb`, returning typed `Error::UnsupportedDatabaseVersion { found, expected, path }` without modifying incompatible PG 17 clusters.
7. **Deterministic Engine Identity**: `super-pglite-rs-sys` and `super-pglite-rs` expose `EngineIdentity` / `engine_identity()` tracking `crate_version`, `pg_version`, `pg_major`, `pg_source_commit`, `engine_tag`, `native_patch_digest`, `target`, `features`, and `artifact_fingerprint`.

## 4. Verification Snapshot (Phase 2)

- **`aarch64-apple-darwin` (local Apple M-series, Clang 21.0.0)**:
  - `./native/build-libpglite.sh`, `./native/relocate-runtime.sh native/out`, `./native/build-extensions.sh pgcrypto pgvector` -> PASS.
  - `cargo fmt --all --check` -> PASS.
  - `cargo clippy --workspace --all-targets -- -D warnings` -> PASS.
  - `cargo test -p super-pglite-rs --test pg18_engine --test crud --test transactions --test persistence` -> PASS (`persistence::reopen_child` remains `#[ignore]`).
  - `cargo test -p super-pglite-rs --features multiple-process --test multiprocess` -> **9/9 PASS** on PostgreSQL 18.7.
  - `cargo test -p super-pglite-rs --features pgcrypto,pgvector --test extensions` -> PASS.
  - Clean-room downstream offline consumer (without `-Wl,-export_dynamic`) -> PASS (`PostgreSQL 18.7`, static `plpgsql`).
- **Remaining Tier 1 Targets**:
  - `x86_64-pc-windows-gnu` compiled PG 18.7 backend, `src/bin/*`, and `static_plpgsql/*.o` cleanly under MSYS2 `MINGW64` before hitting the `ar -M` MSYS path issue now fixed in `native/build-libpglite.sh`. Re-verification on `windows-2022` CI and local Windows 11 GNU host (once reachable) plus `x86_64-unknown-linux-gnu` (`ubuntu-22.04` + Ubuntu 24.04 x64), `aarch64-unknown-linux-gnu` (`ubuntu-24.04-arm`), and `x86_64-apple-darwin` (`macos-15-intel`) executes next in Step 3.
