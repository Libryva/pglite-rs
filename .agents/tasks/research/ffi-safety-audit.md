# FFI Safety & Native Engine Lifecycle Audit (`super-pglite-rs v0.3.0`)

Date: 2026-12-15
Engine: PostgreSQL 18.7 (`REL_18_7-pglite` @ `ab4b4ca1`)

## 1. Audited FFI Boundary Inventory

### C Side (`native/pglite_native.c`, `native/pglite_reset.c`, `pglitec.c`, `postgres.c`)
- `pgl_native_call` / `pgl_native_pump` / `pgl_native_exit`: bounded trampoline stack (`PGL_TRAMP_MAX = 8`), checked against null `entry` (`-1`), underflow (`pgl_tramp_top >= 0 && pgl_tramp_top < PGL_TRAMP_MAX`), and stack depth overflow (`-2`).
- `pgl_native_setup` / `pgl_native_reset`: `pipe(postmaster_alive_fds)` and `fcntl` return values checked; pipes closed and reset to `-1`, `pgl_tramp_top = -1` restored on reset.
- `pgl_recv` / `pgl_send` (`0004` patch on `pglitec.c`): guard against `pgl_read == NULL` / `pgl_write == NULL`.

### Rust Side (`crates/pglite/src/engine.rs`, `db.rs`, `socket/mod.rs`, `live/mod.rs`)
- `read_cb(buffer, max_length)` / `write_cb(buffer, length)`:
  - Zero-length requests return `0` immediately before constructing slices or copying pointers.
  - Null pointers or lengths `> isize::MAX` record `IO` poison and return `-1`.
  - Wrapped in `std::panic::catch_unwind` to prevent Rust panics unwinding across `extern "C"` into PostgreSQL.
  - On shutdown/poison, `dead_read_cb` / `dead_write_cb` returning `-1` are installed before resetting `pglite_active = 0` so no late C call can invoke stale TLS state or fall back to raw `recv(10)`.
- `boot_strings` & `boot_argv`: `Vec<CString>` remains pinned in `Engine` on `pglite-engine` thread until `Close` teardown completes; null-terminated argv pointer array.
- `longjmp` & fatal exits:
  - Normal SQL errors (`ereport(ERROR)`) jump to `pgl_tramp` inside `pgl_native_pump()` (`rc == 100`) and run `PostgresMainLongJmp()` without bypassing live Rust destructors (`read_cb`/`write_cb` hold no RAII guards while C executes).
  - Unexpected native exits (`rc != -1 && rc != 100`, e.g., `FATAL` -> `proc_exit`, or `-2` trampoline overflow) immediately transition `EngineLifecycle` to `EngineState::Poisoned`, deactivate PGlite callbacks, and reject subsequent commands cleanly with `Error::Poisoned`.
  - Normal close sends `Terminate` (`'X'`) through dedicated `terminate_backend()` expecting `rc == 0`.
- Process-global state (`EnvBackup`):
  - Captures `PGUSER`, `PGDATABASE`, `TZ`, `PGTZ`, `PGCLIENTENCODING`, `LANG`, and current working directory before native boot, restoring all of them on pre-close failure or `Close` teardown.
  - Known limitation: while active in-process, `PostgresMain()` mutates process `CWD` (`ChangeToDataDir()`), sets PostgreSQL signal handlers (`SIGHUP`, `SIGINT`, `SIGTERM`, `SIGQUIT`, `SIGALRM`, `SIGPIPE`, `SIGUSR1`, `SIGUSR2`, `SIGFPE`, `SIGCHLD`), and mutates startup env vars. Applications requiring isolation from process-global state should use `multiple-process` (Unix) or dedicated helper processes.
- Heap / Lock safety:
  - Replaced production `.unwrap()`/`try_into().unwrap()`/`duration_since().unwrap()` panics across `engine.rs`, `db.rs`, `live/mod.rs`, and `socket/mod.rs`, plus added `64 MiB` frame size guard in `socket/mod.rs`.

## 2. Lifecycle State Machine & Reopening Disposition

Implemented explicit `EngineState`:
`Uninitialized` -> `Initializing` -> `Ready` -> `Closing` -> `Closed` (or `Poisoned` on fatal native/FFI failure).

- Pre-native failures (`UnsupportedDatabaseVersion`, `InvalidConfig`, `initdb` failure) occur **before** `entered_native = true`, rolling `INPROCESS_STATE` cleanly back to `Uninitialized` so callers can retry valid directories within the same process.
- Idempotent `shutdown()` and `Drop` share `CloseOnDrop`, wait cleanly for thread join, and prevent double-teardown races.
- **Reopening Audit Result (Phase 4 §4.5)**: PostgreSQL 18 retains extensive static C state across subsystems (`TopMemoryContext`, `GUC` tables, `on_proc_exit_list`, WAL/XLog statics, shared memory/LWLocks, pgstat buffers, dynamically registered/loaded extensions), asserting fresh process globals (`GetProcessingMode() == InitProcessing`, `MyCancelKeyLength == 0`) inside `PostgresMain()`. In-process reopening (`open -> close -> open`) cannot be made sound via `BOOTED` flag reset without invasive subsystem-wide static state clearing. **Disposition: Explicitly unsupported in-process**; enforced via `INPROCESS_STATE` + `BOOTED` returning `Error::ReopenUnsupported`, while cross-process reopening works reliably across all Tier 1 targets.

## 3. Verification Evidence

- Unit tests (`cargo test -p super-pglite-rs --lib`): `ffi_callbacks_trap_null_and_zero_lengths` (zero-len, null buffer poison, dead callbacks) and `engine_round_trip_off_thread` PASS.
- Integration test (`crates/pglite/tests/ffi_safety.rs`): verifies pre-C PG17 failure recovery, `AlreadyOpen`, SQL error/`longjmp` recovery in `Ready` state, idempotent `shutdown`/`close`, `ReopenUnsupported`, and restoration of `TZ` & `current_dir` PASS.
- Native C sanitizer check (`clang -fsanitize=address,undefined` on macOS ARM64): verified `pgl_native_call(NULL, ...)`, 100x `pgl_native_setup`/`pgl_native_reset` FD lifecycle cycles, and bounded `PGL_TRAMP_MAX` overflow returning `-2` with zero ASan/UBSan diagnostics (`ASAN_UBSAN_TRAMP_OK`).
