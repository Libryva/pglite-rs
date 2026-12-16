# Release Readiness Checklist — super-pglite-rs v0.3.0

Status: **IN PROGRESS** (2026-12-16). `[x]` means verified on macOS ARM64 with
recorded evidence in `.agents/tasks/planning/production-readiness-v0.3.0/`;
`[ ]` means not verified. Windows/Linux legs require the owner's machines
(Rule: OS-specific work runs on the matching machine).

## Engine and Compatibility
- [x] PostgreSQL 18.7 verified at runtime (macOS ARM64).
- [x] Native engine source and patch lineage documented (`AGENTS.md`, `check-pins.sh`, SBOM).
- [ ] All five Tier 1 targets build successfully (macOS ARM64 verified; Windows GNU/Linux x64 verified in Phase 1; Intel macOS and Linux ARM64 unverified).
- [ ] All five Tier 1 targets link successfully.
- [ ] All five Tier 1 targets execute real database operations (macOS ARM64 and Windows GNU verified; Linux x64 Phase 1; Intel macOS/Linux ARM64 unverified).
- [x] Clean downstream consumption verified (macOS: packaged `.crate` consumer, offline, no env overrides, 2026-12-16).
- [x] No undocumented consumer-side build workarounds (static extension registration removed the macOS/Linux `-export_dynamic` need).

## Extensions and ORM
- [ ] Native pgvector works across all Tier 1 targets (macOS ARM64 verified).
- [ ] Native pgcrypto works across all Tier 1 targets (macOS ARM64 verified).
- [x] HNSW and IVFFlat validated (distance-profile equality with exact search, planner index path asserted).
- [x] Diesel works (macOS ARM64, TCP gateway).
- [x] Diesel Async works (macOS ARM64, TCP gateway).
- [x] Diesel migrations validated (macOS ARM64, idempotent rerun).
- [x] In-process ORM connectivity validated (macOS ARM64).
- [x] Gateway authentication and isolation verified (SCRAM-SHA-256, single-session admission; MP TCP also SCRAM-gated).

## Safety and Durability
- [x] Native FFI audit completed (`ffi-safety-audit.md`; hardened in Phase 4).
- [x] No unresolved critical memory-safety defects (macOS ARM64; ASan/UBSan harness).
- [x] Data checksums enabled by default (Phase 5).
- [x] Committed-data durability verified (SIGKILL tests).
- [x] Crash recovery verified.
- [x] Disk-full behaviour verified (`RLIMIT_FSIZE` scenario).
- [x] Database ownership verified (exclusive data-dir lock).
- [x] Graceful shutdown verified.
- [x] Reopening verified or explicitly unsupported (explicitly unsupported: `ReopenUnsupported`; one boot per process).
- [x] No destructive automatic database recovery (corrupt clusters preserved).

## Storage and Recovery
- [x] Runtime extraction verified (validated archive, manifest, self-repair).
- [x] Concurrent extraction verified (cross-process lock + lease).
- [x] Runtime corruption detection verified.
- [x] Runtime cleanup verified (lease-safe GC).
- [x] Physical backup verified (offline lock, manifest, atomic restore).
- [x] Logical backup verified (bundled pg_dump/pg_restore).
- [x] Restoration safety verified (verify-first, non-empty target refused).
- [x] PostgreSQL 17-to-18 migration verified (real 17.5 cluster, data + sequences preserved).
- [x] Version incompatibility detection verified (`PG_VERSION` check with preservation).

## Performance
- [x] Reproducible benchmark suite (Criterion, `benches/engine.rs`).
- [x] Platform-specific startup measurements (macOS ARM64).
- [x] Idle CPU measurements (0.00% over 3 s idle).
- [x] Memory measurements (RSS ~33 MiB).
- [x] Query throughput and latency measurements.
- [x] Vector benchmark results.
- [x] Memory soak tests (30 s mixed load: peak growth 176 KiB, flat).
- [x] Material regressions investigated (none; uncached point query explained, cached path matches baseline).
- [x] No durability compromises.

## Distribution and Maintenance
- [x] Native artifact integrity verified (SHA-256 pinned fallback table + cache markers).
- [x] Cache integrity verified (`.verified.sha256`).
- [x] Offline build path verified (clean-room consumer, `--offline`).
- [x] Package contents verified (`cargo package` for the lib crate; payload staged).
- [x] License notices verified (bundled in every crate + SBOM).
- [ ] CI/CD matrix passing (no hosted CI used for verification; Windows/Linux legs unverified on owned devices).
- [x] Public documentation accurate (README feature/API sections current).
- [x] Upstream synchronization documented (`AGENTS.md`).
- [x] MSVC feasibility report complete (`windows-msvc-feasibility.md`).
- [x] Audit findings P-01 through P-20 have explicit dispositions (tracker §Audit dispositions: 11 resolved, 8 partial, 1 open, 1 by design).

## Release Mechanics
- [ ] Tag `v0.3.0` cut on `release` and the tag-gated publish workflow run.
- [ ] `super-pglite-rs` family published to crates.io (needs the owner's token).
- [ ] Downstream pin cutover in the consuming application.
