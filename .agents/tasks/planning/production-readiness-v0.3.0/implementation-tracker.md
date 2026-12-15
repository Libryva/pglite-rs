# Implementation Tracker — super-pglite-rs v0.3.0

Branch: `feat/v0.3.0-production-readiness` (branched from `release` @ `dd093bc`)
Target Version: `0.3.0`

| Phase | Name | Status | Key Evidence / Notes |
|---|---|---|---|
| Phase 0 | Baseline, research and reproducibility | **COMPLETED** | Submodule initialized; `upstream` remote configured; PG 17.5 baseline bench + Mac/Linux/Win failures reproduced |
| Phase 1 | Native artifact distribution & linking | **COMPLETED** | `.zst` artifact resolution, static `libz-sys`, Windows `ws2_32`/`secur32`/`advapi32`, `MINGW64` + `_ispunct_l -> _isctype_l` patch (`0013`), `relocate-runtime.sh` strip+clean, explicit MSVC/musl/gnullvm target checks, `THIRD-PARTY-NOTICES.md` bundled in all 7 crates; verified cleanly on macOS ARM64, Ubuntu 24.04 x64 (zero `-lz` shim), and Windows 11 GNU `WinLibs.POSIX.MSVCRT` (zero shims), plus clean-room `.crate` offline consumers on all three OSes. Note: downstream binary `dlopen` of dynamic extensions on macOS/Linux needs static extension registration (`pgl_register_static_ext`, scheduled Phase 2/6) to avoid consumer `-Wl,-export_dynamic`. |
| Phase 2 | PostgreSQL 18.7 native engine upgrade | **IN VERIFICATION (3/5 TIER 1 VERIFIED; WIN/INTEL CI RUNNING)** | Pinned `REL_18_7-pglite` (`ab4b4ca1`); migrated patches `0001..0017` (`0014` `MyCancelKey`, `0015` AIO `io_method=sync`, `0016` static ext `dfmgr.c`, `0017` `PostgresMain` unshadowed globals, static `plpgsql` + Win `ar -M` relative path fix); PG 18.7 PASS on `aarch64-apple-darwin`, `x86_64-unknown-linux-gnu` (`ubuntu-22.04` CI + clean Ubuntu 24.04 x64 w/o `zlib1g-dev` or `-Wl,-export_dynamic`), and `aarch64-unknown-linux-gnu` (`ubuntu-24.04-arm` CI); `x86_64-apple-darwin` & `x86_64-pc-windows-gnu` (switched to `C:/mingw64` `mingw-w64` v12 MSVCRT) queued in CI. |
| Phase 3 | Cross-platform native compatibility | **IN VERIFICATION (MACOS VERIFIED; TIER 1 CI RUNNING)** | Added `EXE_SUFFIX`, `"NUL"` vs `"/dev/null"`, typed `InvalidConfig` for NUL/unrepresentable paths, Unix `OsStrExt` non-UTF-8 CString conversion, Windows `GetShortPathNameW` + `WideCharToMultiByte` lossless ACP path handling, Defender `PermissionDenied` extraction rename retry + exe integrity check, `unused_dependencies` cleanup, `WinLibs` `mingw-w64` v12 Windows build fix, and `cross_platform_paths` test suite (`spaces`, `café`, `日本語`, deep paths, cross-process reopen). |
| Phase 4 | FFI safety & native engine lifecycle | PENDING | `catch_unwind`, pointer/length checks, typed errors, env/CWD audit, lifecycle & reopen audit |
| Phase 5 | Database durability & crash recovery | PENDING | `--data-checksums` default, fsync/WAL verification, dir lock, crash/disk-full tests |
| Phase 6 | Native PostgreSQL extension parity | PENDING | `pgvector` + `pgcrypto` + `pg_trgm` + `unaccent` across all 5 Tier 1 targets incl. Windows GNU |
| Phase 7 | Cross-platform Diesel & connectivity | PENDING | Loopback TCP SCRAM gateway, single-session guard, Diesel/Diesel-Async/SQLx tests on all Tier 1 |
| Phase 8 | Runtime extraction & lifecycle | PENDING | Manifest verification, cross-process lock, atomic extract, self-repair, lease-safe GC |
| Phase 9 | Optional multi-process execution | PENDING | Parent-death guards, orphan reaper, TCP SCRAM auth, Windows Job Object evaluation |
| Phase 10 | Backup, restore & PG17->PG18 migration | PENDING | Consistent snapshot/offline backup, `pg_dump`/`pg_restore`, traversal-safe restore, PG17->18 workflow |
| Phase 11 | Database maintenance & public Rust APIs | PENDING | `exec_affected`, `query_one`/`opt`, streaming, statement cache, validated GUCs, maintenance ops |
| Phase 12 | Performance & resource optimization | PENDING | Criterion + resource suite vs PG 17.5 baseline across 10k/100k/1M and vector workloads |
| Phase 13 | Supply-chain security & integrity | PENDING | Pinned SHAs, cache integrity, archive safety, SBOM/provenance metadata, notices |
| Phase 14 | Windows MSVC feasibility research | PENDING | Technical POC and report (`windows-msvc-feasibility.md`) |
| Phase 15 | GitHub-hosted CI/CD & release readiness | PENDING | 5-target native matrix, clean-room `.crate` smoke, SHA-pinned actions, docs currency |
