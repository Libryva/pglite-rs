# Platform Verification Matrix — super-pglite-rs v0.3.0

## Phase 0 Baseline Verification (2026-12-15, PG 17.5 @ `dd093bc`)

| Tier 1 Target | Native Toolchain Verified | Build & Link (Stock) | Runtime Execution (Baseline) | Key Phase 0 Findings |
|---|---|---|---|---|
| `aarch64-apple-darwin` | Apple clang 21.0.0, rustc 1.99.1 | FAIL without `PGLITE_LIB_DIR` (`pgcrypto` 404); PASS with extracted payload | PASS (`super-pglite-rs` default 13+2i + `extensions` tests pass) | Missing `.zst` gate in artifact crates; 404 on unpopulated Libryva releases |
| `x86_64-apple-darwin` | Apple clang (cross target); no Rosetta locally | Not run locally | Deferred to CI (`macos-15-intel` / x64 runner) | Same `.zst` artifact gate issue |
| `x86_64-unknown-linux-gnu` | Ubuntu 24.04.5 LTS, gcc, rustc 1.100.1, glibc 2.39 | **FAIL stock (`unable to find library -lz`)**; PASS with `libz.so` shim | PASS (`crud` and `transactions` pass with extracted payload + `libz.so` symlink) | Stock Linux without `zlib1g-dev` lacks `libz.so` symlink -> static `libz-sys` needed |
| `aarch64-unknown-linux-gnu` | Not available locally | Deferred to CI (`ubuntu-24.04-arm`) | Pending CI | Must verify native build, link, and runtime on ARM64 Linux runner |
| `x86_64-pc-windows-gnu` | Windows 11 x86_64, rustc 1.99.1, MSYS2 + WinLibs | **FAIL stock (`ld.exe: cannot find -lz`)** | Blocked on `-lz` + `advapi32` + `_ispunct_l` UCRT mismatch | Requires `libz-sys` static + `advapi32` + `MINGW64` MSVCRT engine build |

## Tier 2 Target Probes (Phase 0)

| Target | Result | Finding |
|---|---|---|
| `x86_64-pc-windows-msvc` | FAIL exit 101 | Build script falls through to curl 404 for `pglite-x86_64-pc-windows-msvc.tar.gz` instead of explicit error |
| `x86_64-pc-windows-gnullvm` | `target_env="gnu"`, `target_abi="llvm"` | Shares `target_env="gnu"` cfg; UCRT vs MSVCRT archive compatibility to be verified |

## Phase 1 Native Artifact & Linking Verification (2026-12-15, PR/Branch `feat/v0.3.0-production-readiness`)

| Target | Payload & Environment Tested | Build / Link | Runtime / Clean-Room Verification | Notes |
|---|---|---|---|---|
| `aarch64-apple-darwin` | Staged 0.2.7 `.zst` + `.tar.gz` exts; isolated `HOME`; `--offline`; `PGLITE_LIB_DIR` unset | PASS (`cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`) | PASS (`extensions` with `pgvector,pgcrypto`, `multiprocess` all 9 tests incl. `spawn_smoke`, `linkage`, clean-room `.crate` offline consumer SQL CRUD) | `super-pglite-rs-lib-aarch64-apple-darwin` `.crate`: 7.9 MiB. Dynamic extension `dlopen` (`plpgsql.dylib`/`vector.dylib`) fails in downstream consumers lacking `-Wl,-export_dynamic`; Phase 2/6 will generalize `pgl_register_static_ext` cross-platform. |
| `x86_64-unknown-linux-gnu` | Ubuntu 24.04.5 LTS without `zlib1g-dev` or `/lib/.../libz.so`; staged 0.2.7 `.zst` + exts; `PGLITE_LIB_DIR` unset | PASS (`libz-sys` static resolves `-lz` cleanly) | PASS (`crud`, `transactions`, `extensions`, `socket_gateway`, `multiprocess` 9 tests, `linkage`, clean-room `--offline` consumer `LINUX_CLEAN_CONSUMER_OK`) | Clean removal of OS `-lz` symlink workaround confirmed. |
| `x86_64-pc-windows-gnu` | Windows 11 x86_64; MSYS2 `MINGW64` GCC + `0013` `win32_port.h` patch + `relocate-runtime.sh`; linked + executed under stock `WinLibs.POSIX.MSVCRT` (zero shims, `PGLITE_LIB_DIR` unset) | PASS (`cargo test` + clean-room consumer `.exe`) | PASS (`linkage`, `copy`, `crud`, `options`, `tempclean`, `transactions`, `live`, `notify`, `persistence`, clean-room offline consumer `WINDOWS_CLEAN_CONSUMER_OK` with regex `[[:punct:]]`) | Resolved UCRT `__imp__ispunct_l` in `mingw-w64` headers cleanly via `_isctype_l((c), _PUNCT, (loc))`. `libpglite.a` at `zstd -19` = 3.94 MiB; `relocate-runtime.sh` now strips EXEs/DLLs cleanly to stay under crates.io 10 MiB limit. |
| `x86_64-pc-windows-msvc` | Native Windows 11 host (`cargo check -p super-pglite-rs-sys --target x86_64-pc-windows-msvc`) | Expected FAIL exit 101 | Fails early in `validate_target()` with explicit Tier 1 GNU instruction | Eliminates silent fallthrough to `curl` 404. |
| `x86_64-pc-windows-gnullvm` | Inspected `validate_target()` gating | Rejected by default unless `PGLITE_ALLOW_UNSUPPORTED_TARGET=1` + `PGLITE_LIB_DIR` | Requires LLVM-MinGW UCRT/libc++ (`CLANG64`), distinct from `MINGW64` MSVCRT | Deferred Tier 2 evaluation; not mixed with Tier 1 `x86_64-pc-windows-gnu`. |
| `x86_64-apple-darwin`, `aarch64-unknown-linux-gnu` | Workspace manifests & `lib-*/build.rs` updated; CI workflow updated | Cross-target `lib-*` unit test/doc check ok on macOS; native build/run pending CI runner | Pending GitHub-hosted runner execution (`macos-15-intel`, `ubuntu-24.04-arm`) | Tracked for Phase 2 + Phase 15 CI execution. |


## Phase 2 PostgreSQL 18.7 Verification (2026-12-15, Branch `feat/v0.3.0-production-readiness`)

| Target | Payload & Environment | Build / Link | Runtime Execution | Notes |
|---|---|---|---|---|
| `aarch64-apple-darwin` | Native `ab4b4ca1` PG 18.7 + `0001..0017` + static `plpgsql` + Phase 3 path fixes | PASS (`cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, 0 warnings) | PASS (`pg18_engine`, `cross_platform_paths`, `dumprestore`, `crud`, `transactions`, `persistence`, `multiprocess` 9/9, `extensions` w/ `pgcrypto,pgvector`, offline clean consumer `CLEAN_PG18_PLPGSQL_OK`) | CI `macos-15` hit 15m hosted queue capacity limit (`macos-latest` set); local native ARM64 verified directly. |
| `x86_64-unknown-linux-gnu` | CI `ubuntu-22.04` (`gcc 11.4`, `4m19s`) + clean Ubuntu 24.04 x64 host (no `zlib1g-dev`) | PASS (`libpglite.a.zst` 4.2 MiB, `pglite-runtime.tar.zst` 4.8 MiB) | PASS on CI (`test`, `replica 15/17/18`, `release`) AND clean Ubuntu 24.04 x64 (`linkage`, `pg18_engine`, `crud`, `transactions`, `persistence`, `multiprocess` 9/9, `socket_gateway`, `extensions`, clean consumer `LINUX_PG18_CLEAN_CONSUMER_OK` w/o `-Wl,-export_dynamic`) | Zero OS `-lz` shim and zero consumer linker flags needed. |
| `aarch64-unknown-linux-gnu` | CI `ubuntu-24.04-arm` (`4m17s`) | PASS (`.zst` total ~9.0 MiB < 10 MiB limit) | PASS (`cargo test --workspace`, `multiprocess`, `socket_gateway`, `extensions`, staged `.zst` build) | Artifact `lib-aarch64-unknown-linux-gnu` uploaded cleanly. |
| `x86_64-pc-windows-gnu` | CI `windows-2022`: `C:/mingw64/bin/gcc` (`gcc 14.2.0`, `mingw-w64` v12 MSVCRT) + `MAKE=/usr/bin/make` + static `zlib` (`49583226437`) | **PASS** (`Build libpglite (Windows)` + `Relocate runtime libs` + `cargo test` links cleanly with zero shims!) | **PASS**: `engine` unit tests (`ffi_callbacks_trap_null_and_zero_lengths`, `engine_round_trip_off_thread`), `copy_in_and_out`, spaces (`folder with spaces/sub dir/cluster`), Latin (`café-naïve cluster`), CJK (`pglite-日本語-dir`). Isolated failure in `cross_platform_paths`: 8-segment 271-char `deep` path failed `initdb.exe` mkdir because `GetShortPathNameW` lacked `\\?\` prefix past `MAX_PATH`; fixed `win32_short_wide` to canonicalize (`\\?\`) before `GetShortPathNameW` then strip `\\?\`. | Re-verifying full Windows test suite alongside Phase 6 extension matrix. |
| `x86_64-apple-darwin` | CI `macos-15-intel` (`49574287404`, `32m30s`) | **PASS** (`Build libpglite`, `Relocate`, `Build extensions`, `Stage + verify lib-crate payload`) | **PASS** (`Tests (Unix)` & `lib-x86_64-apple-darwin` artifact complete) | Verified natively on Intel macOS. |

## Owned-device verification (2026-12-17)

| Target | Device | Result | Notes |
|---|---|---|---|
| `aarch64-apple-darwin` | this Mac | PASS | workspace 99 passed/0 failed; fmt + clippy clean |
| `x86_64-apple-darwin` | this Mac + Rosetta 2 (owned hardware, not hosted CI) | PASS | engine rebuilt x86_64 under Rosetta (`CC` wrapper pinning `-arch x86_64`); workspace 99 passed/0 failed on the Intel target. Rosetta is emulation: runtime correctness verified, performance numbers not representative. |
| `x86_64-pc-windows-gnu` | owner's Windows 11 machine via `hc` | PASS — default-feature lanes only | Native engine build exit 0 (MSYS2 MINGW64 + OpenSSL), then `cargo test -p super-pglite-rs -p super-pglite-rs-sys --target x86_64-pc-windows-gnu` with default features (`socket`): TEST_EXIT:0 — lib 9/9, backup incl. restore child, logical backup, tcp gateway (plain), public API, runtime, crud, durability, ffi, cross-platform paths, dumprestore, transaction. Not run on Windows: `extensions` and `vector_indexes` (feature-gated pgcrypto/pgvector/pg_trgm/unaccent) and the `gateway-tests` ORM lanes (Diesel, Diesel-async, SQLx, migrations) — those binaries compiled to zero tests there. The four extensions are compiled and linked into the archive on Windows, but no `CREATE EXTENSION` has executed there. Correction 2026-12-19: the earlier wording of this row listed 'extensions' among the passing suites. |
| `x86_64-pc-windows-msvc` | owner's Windows 11 machine via `hc` | EXPECTED FAIL | explicit `validate_target` message (no silent 404) |
| `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` | `linux-dev3` | BLOCKED | machine lacks bison/flex/patchelf/zstd/pkg-config/libssl-dev and has no `sudo`; unreachable 2026-12-19 (`hc machine ls` state `unreachable`, no `android-dev3` node online in Tailscale). Native engine cannot be built there until the owner installs build deps |
| `x86_64-unknown-linux-gnu` (hosted `ci` log, read for diagnosis only) | hosted `ubuntu-22.04` | FAILING since `60aa457` | Not verification. 12 consecutive `pull_request` runs: every Linux job fails in `orphan::tests::reaps_a_real_orphaned_fake_postmaster` (`orphan.rs:222`, 'expected to reap the orphan') and the job is torn down at that moment; the leftover fake `postgres` shows up in the runner's orphan cleanup. Not root-caused — needs `linux-dev3`. The hosted `macos-latest` job has not completed since `4581f49` (every later run is cancelled about 15 minutes in, before any step). |

Windows fixes made while verifying (all committed): generated `win32ver.rc` (+`pg_config.h`) for PGXS ext builds, prefix-based extension packaging (drive-letter `DESTDIR` broke), portable sha256, `cygpath -m` for `ar` archive members, `BUILDING_DLL` static objects with auto-import for the throwaway DLL link, `crypt32`/`bcrypt` link libs, `win32ver.o` excluded from the merged archive, `dispatch_notifications_to` cfg widened, `drop(file)` before backup rename, bigint casts in `stats()`, unix-gated migration test, root-dir symlink rejection.

Machine state 2026-12-19: the Windows PC is offline on Tailscale (`offline, last seen 1d ago`, port 22 closed) and `linux-dev3` is unreachable.

## 2026-12-21 — macOS and Linux first; Windows deferred

Owner direction (2026-12-21): macOS and Linux are the primary devices; Windows
verification and release payloads are deferred. The Windows rows above stay as
evidence of what ran before the deferral.

| Target | Device | Result | Notes |
|---|---|---|---|
| `aarch64-apple-darwin` | this Mac | PASS | reaper rework `70261ea`: workspace + multi-process lane 115 passed / 0 failed, clippy `-D warnings` and fmt clean; the 5 reaper unit tests pass in three consecutive runs |
| `x86_64-unknown-linux-gnu` (reaper unit tests only) | `linux-dev3` via `hc` (proved: hostname `android-dev3`, whoami `dev3`, Ubuntu 24.04.5, kernel 7.0.0-1021-aws, hc 0.1.23) | PASS | `crates/pglite/src/orphan.rs` compiled standalone with the two lock helpers copied verbatim from `engine.rs` (`rustc` 1.100.1): 5 passed / 0 failed directly, and 5 passed / 0 failed under a process that sets `PR_SET_CHILD_SUBREAPER` — the environment in which the old code failed with "expected to reap the orphan" (reproduced on this machine 2026-12-21 before the fix) |
| `x86_64-unknown-linux-gnu` (engine lanes) | `linux-dev3` | PENDING | build dependencies now available without root in `~/pglite-verify-20261221/deps` (bison, flex, m4, patchelf, pkg-config, libssl-dev, zlib1g-dev, extracted with `dpkg -x` from a private apt state); engine build and full test lanes not run yet |
| `x86_64-pc-windows-gnu` | owner's Windows PC | DEFERRED | owner direction 2026-12-21; PC also offline (Tailscale `offline`) |

## 2026-12-22 — Linux ARM64 verified on the owner's Docker Ubuntu; boot death fixed

Environment: owner's macOS Docker Desktop, container `pglite-ubuntu`,
`ubuntu:latest` arm64 (24.04 base), rustc 1.100.1 stable, 1 GB shm, root.
Fresh clone of `feat/v0.3.0-production-readiness` @ `b97af03` + the fix set
under test. This doubles as the `aarch64-unknown-linux-gnu` owned-device
gate (hosted `ubuntu-24.04-arm` remains the second Linux ARM leg).

- Engine: build exit 0 from scratch, including source-built static OpenSSL
  3.5.4 + zstd 1.5.7 (distro `libcrypto.a` drags in jitterentropy/zstd
  externals on arm64; the merged engine archive is self-contained).
- Lanes: relocate 0, fmt 0, clippy `-D warnings` 0, workspace tests all
  green after relocate (the single earlier failure was the known
  missing-relocate `logical_backup` NotFound), multiprocess 12 passed /
  0 failed, socket gateway 0, orm 0, extension build 0, extension tests 0.
- ROOT CAUSE of the boot death: upstream `initDummyPort` used stdout
  (fd 1) as the dummy client socket. macOS kqueue registers any ident;
  Linux epoll rejects regular files and /dev/null with EPERM → ereport
  FATAL inside pq_init → top-level longjmp → `exit(100)` killed the host
  because pgl_startPGlite ran outside any trampoline frame. Diagnosed
  with gdb (catch syscall exit_group) on the container.
- Fixes: patch `0018-dummy-port-socketpair-native` (real AF_UNIX
  socketpair; WIN32 keeps fd 1); `pgl_start_entry` /
  `pgl_process_startup_entry` trampoline entries wrap the boot stages so
  startup FATALs become `Err(Boot)` instead of process death (also fixes
  the latent HBA-load host death on every platform);
  `parent_death_kills_postmaster` reads `/proc/<pid>/stat` state since a
  zombie answers `kill(pid, 0)` and container PID 1 never reaps orphans.
- macOS re-certification with the same tree: all 11 lane steps exit 0,
  workspace 102 passed / 0 failed.
