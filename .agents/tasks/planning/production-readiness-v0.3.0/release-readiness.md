# Release Readiness Checklist — super-pglite-rs v0.3.0

Status: **IN PROGRESS (Phases 0-5 implemented on `feat/v0.3.0-production-readiness`, pushed @ `05f149d` 2026-12-16; Tier-1 CI run 49750443208 dispatched 2026-12-16; Phases 6-15 pending)**

## Engine and Compatibility
- [ ] PostgreSQL 18 verified at runtime.
- [ ] Native engine source and patch lineage documented.
- [ ] All five Tier 1 targets build successfully.
- [ ] All five Tier 1 targets link successfully.
- [ ] All five Tier 1 targets execute real database operations.
- [ ] Clean downstream consumption verified.
- [ ] No undocumented consumer-side build workarounds.

## Extensions and ORM
- [ ] Native pgvector works across all Tier 1 targets.
- [ ] Native pgcrypto works across all Tier 1 targets.
- [ ] HNSW and IVFFlat validated.
- [ ] Diesel works across all Tier 1 targets.
- [ ] Diesel Async works across all Tier 1 targets.
- [ ] Diesel migrations validated.
- [ ] In-process ORM connectivity validated.
- [ ] Gateway authentication and isolation verified.

## Safety and Durability
- [ ] Native FFI audit completed.
- [ ] No unresolved critical memory-safety defects.
- [ ] Data checksums enabled by default.
- [ ] Committed-data durability verified.
- [ ] Crash recovery verified.
- [ ] Disk-full behaviour verified.
- [ ] Database ownership verified.
- [ ] Graceful shutdown verified.
- [ ] Reopening either verified or explicitly unsupported.
- [ ] No destructive automatic database recovery.

## Storage and Recovery
- [ ] Runtime extraction verified.
- [ ] Concurrent extraction verified.
- [ ] Runtime corruption detection verified.
- [ ] Runtime cleanup verified.
- [ ] Physical backup verified.
- [ ] Logical backup verified.
- [ ] Restoration safety verified.
- [ ] PostgreSQL 17-to-18 migration verified.
- [ ] Version incompatibility detection verified.

## Performance
- [ ] Reproducible benchmark suite.
- [ ] Platform-specific startup measurements.
- [ ] Idle CPU measurements.
- [ ] Memory measurements.
- [ ] Query throughput and latency measurements.
- [ ] Vector benchmark results.
- [ ] Memory soak tests.
- [ ] Material regressions investigated.
- [ ] No durability compromises.

## Distribution and Maintenance
- [ ] Native artifact integrity verified.
- [ ] Cache integrity verified.
- [ ] Offline build path verified.
- [ ] Package contents verified.
- [ ] License notices verified.
- [ ] CI/CD matrix passing.
- [ ] Public documentation accurate.
- [ ] Upstream synchronization documented.
- [ ] MSVC feasibility report complete.
- [ ] Audit findings P-01 through P-20 have explicit dispositions.
