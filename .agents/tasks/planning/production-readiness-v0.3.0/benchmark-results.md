# Benchmark Results — super-pglite-rs v0.3.0

## Hardware & Environment — Reference Baselines

- **macOS ARM64 Baseline Host**: Apple M4 class, 16 GB RAM, macOS, rustc 1.99.1, Apple clang 21.0.0 (engine binary built with Apple clang 15.0.0), release build (`opt-level=3`, `lto="thin"`).

## PostgreSQL 17.5 Baseline (Measured 2026-12-15, pre-PG18 upgrade)

| Metric | PG 17.5 Value | Notes |
|---|---|---|
| Release binary size (`pgvector` on) | 29,950,416 B (28.56 MiB) | Scratch consumer binary |
| Cold open (initdb + extract + boot) | 1006.05 ms | Disposable temp data & runtime dirs |
| Warm open (existing data dir) | 4.31 ms | New process, pre-extracted runtime |
| Create table + index + 10k rows | 13.09 ms | `generate_series(1, 10000)` |
| 200 point queries (`SELECT ... WHERE id=$1`) | 4.16 ms (~20.8 µs/query) | Parameterized binary protocol |
| Vector batch insert (1k x 384d) | 5.90 ms | `generate_series(1, 1000)` |
| 50x kNN cosine search (1k x 384d, seq scan) | 12.16 ms (~243 µs/query) | `ORDER BY emb <=> $1 LIMIT 5` |
| Cold close | 3.02 ms | Graceful in-process shutdown |
| Warm close | 0.87 ms | Graceful in-process shutdown |
| Cold Max RSS | 34,521,088 B (32.9 MiB) | `/usr/bin/time -l` |
| Warm Max RSS | 11,665,408 B (11.1 MiB) | `/usr/bin/time -l` |
| Extracted runtime on disk | 20,084 KB (19.6 MiB) | Base + `pgvector` |
| Data directory size (10k rows + 1k vectors) | 41,428 KB (40.5 MiB) | Post-cold run |
| Packaged `.zst` lib crate sizes (0.2.7 upstream) | 3.8-4.0M `.a.zst` + 3.9-4.8M `.tar.zst` | Total ~8.0-8.8 MiB per target |

*(PG 18.7 and optimized v0.3.0 measurements will be added here under identical hardware and durability parameters.)*
