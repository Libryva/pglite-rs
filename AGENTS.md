# super-pglite-rs — agent instructions

This is the authoritative instruction file for this repository
(`Libryva/super-pglite`). `CLAUDE.md` only points here.

## Identity and branches

- The published crates are the `super-pglite-rs` family; the Rust library
  import stays `pglite`. This repository is where engine defects are
  reported and fixed — downstream applications consume the published
  crates.io packages at an exact pinned version, never a git or path
  dependency on this repo.
- `release` is the production and default branch: what the default
  branch points at is the production-ready line.
- **All branches are created from `release` only** (owner direction,
  2026-12-15): every new feature, fix, or hotfix branch starts from the
  current `release` HEAD and merges back into `release`. Never create a
  branch from `main` — it is not a branching base.
- Package names: `super-pglite-rs`, `super-pglite-rs-sys`, and
  `super-pglite-rs-lib-<target>` for each target. Directory names under
  `crates/` (`pglite/`, `pglite-sys/`, `lib-<target>/`) are historical
  and stay as they are unless the release workflow's staging paths move
  in the same change.

## Platform contract

- First-class targets: `aarch64-apple-darwin`, `x86_64-apple-darwin`,
  `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, and
  `x86_64-pc-windows-gnu`. The crate exists so embedded PostgreSQL works
  on all of them; a target that only builds on its own platform's runner
  is not done.
- Priority (owner direction, 2026-12-21): macOS and Linux are the primary
  devices. Windows verification and release payloads are deferred until the
  owner re-prioritizes them — Windows stays a declared first-class target
  and keeps its code, but no Windows lane holds up a release meanwhile.
- Verify on the target itself: host passes never prove another platform.
  Run the target's test slice (workspace tests on the host target; the
  Windows GNU test lane in `release.yml`) and say plainly which targets
  were actually exercised in any status report.

## Compatibility surfaces — change only with downstream in the same cutover

- Library names `pglite` / `pglite_sys` and the `links = "pglite"`
  metadata: downstream code imports `pglite::…` unchanged.
- Environment variables `PGLITE_LIB_DIR` and `PGLITE_RUNTIME_DIR` keep
  their names.
- The runtime extraction prefix `pglite-rs-runtime-` keeps its name:
  downstream boot sweeps key on it. Renaming it is a coordinated change
  with the consuming application, never a drive-by.
- The build-time download cache is `~/.cache/super-pglite-rs/` (legacy
  `~/.cache/pglite-rs/` caches are simply no longer read).

## Versioning and publishing

- One version source: `[workspace.package] version` in the root
  `Cargo.toml`. Every internal `version = "…"` / `version = "=…"` must
  match it; `cargo metadata` must resolve the workspace before any
  publish attempt.
- Releases are tag-driven (`v<version>` on `release`). The release
  workflow builds the native payload per target, stages it into the
  lib crates, and publishes in dependency order: the five
  `super-pglite-rs-lib-<target>` crates first (`--allow-dirty
  --no-verify`, payloads staged), then `super-pglite-rs-sys`, then
  `super-pglite-rs`. Never publish a lib crate from a plain checkout
  with an empty `lib/` — that ships a crate with no engine.
- The build scripts' download fallback (`RELEASE_BASE`) points at this
  repository's releases; keep it pointed here.
- After a publish, downstream pin bumps (consuming app's `Cargo.toml`,
  its pin-tag constant and tests, its cache-seeding script) are a
  separate change in that repository.

## Code conventions

- Surgical changes: every changed line traces to the request; match the
  surrounding style, no adjacent cleanups.
- Propagate errors with `?`; keep one unified error type per crate
  (`thiserror`), no stringly-typed failures across the public API.
- No AI attribution or co-author trailers in commits, ever.
