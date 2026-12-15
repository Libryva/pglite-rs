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
| `aarch64-apple-darwin` | Native `ab4b4ca1` PG 18.7 + `0001..0017` + static `plpgsql` | PASS (`cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`) | PASS (`pg18_engine`, `crud`, `transactions`, `persistence`, `multiprocess` 9/9, `extensions` w/ `pgcrypto,pgvector`, offline clean consumer `CLEAN_PG18_PLPGSQL_OK` w/o `-Wl,-export_dynamic`) | Verifies `PostgreSQL 18.7`, `data_checksums=on`, `io_method=sync`, `uuidv7()`, PG 17 `UnsupportedDatabaseVersion` guard, static `plpgsql`. |
| `x86_64-pc-windows-gnu` | MSYS2 `MINGW64` `gcc` | Compiled backend + `src/bin/*` + `static_plpgsql/*.o`; hit `ar -M` `/c/...` path failure, fixed in `native/build-libpglite.sh` (`../static_plpgsql/*.o`) | Pending re-run (`windows` host offline + GitHub CI `windows-2022`) | Blocked locally only by Win32 `ar.exe` stdin path syntax (fixed) and remote Windows host unreachable. |
| `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-apple-darwin` | CI matrix (`ubuntu-22.04`, `ubuntu-24.04-arm`, `macos-15-intel`) + clean Ubuntu 24.04 x64 runtime | Pending CI trigger (Step 3) | Pending CI trigger | Workflow cache key updated to include `postgres-pglite` gitlink SHA and `macos-15` ARM64 runner. |
