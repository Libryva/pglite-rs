# Windows MSVC Feasibility Report

Status: research complete on macOS (2026-12-16); runtime POC on Windows is
**UNVERIFIED** (the Windows machine was SSH-unreachable during this work).

Scope: can `super-pglite-rs` support `x86_64-pc-windows-msvc` (and what would
it take), versus the supported Tier 1 `x86_64-pc-windows-gnu` target?

## Evidence gathered on this Mac

### 1. Target validation is explicit and now unit-tested

`crates/pglite-sys/build.rs` rejects unsupported targets with specific
messages instead of falling through to a download 404. The decision logic was
extracted to `crates/pglite-sys/src/target_support.rs` and is shared by the
build script (`include!("src/target_support.rs")`) and the library's unit
tests:

```
cargo test -p super-pglite-rs-sys --lib target_support
test target_support::tests::msvc_is_rejected_with_the_gnu_instruction ... ok
test target_support::tests::gnullvm_is_tier2_and_musl_is_rejected ... ok
test target_support::tests::tier1_targets_are_supported ... ok
test target_support::tests::unknown_targets_fall_back_to_the_generic_message ... ok
test target_support::tests::armv7_windows_is_rejected ... ok
test result: ok. 5 passed; 0 failed
```

MSVC message: "super-pglite-rs does not support Windows MSVC target
`x86_64-pc-windows-msvc`. Use the supported Tier 1 GNU toolchain target
`x86_64-pc-windows-gnu` (`rustup target add x86_64-pc-windows-gnu`)."
gnullvm is Tier 2 (needs `PGLITE_ALLOW_UNSUPPORTED_TARGET=1` +
`PGLITE_LIB_DIR`); musl is rejected with the two supported Linux triples.

### 2. Cross-target probe on macOS (executed, then targets removed)

With `rust-std` for `x86_64-pc-windows-msvc` installed, `cargo check -p
super-pglite-rs-sys --target x86_64-pc-windows-msvc` never reaches our build
script: the dependency chain fails first in `libz-sys` with
`src/zlib/zconf.h:456:14: fatal error: 'sys/types.h' file not found` (no
Windows SDK / MSVC headers on macOS). The gnullvm probe similarly fails in
`cc-rs` with `failed to find tool "x86_64-w64-mingw32-clang"`. Tooling present
on this Mac: `lld-link` (yes), `clang-cl` (no; Xcode clang can run
`--driver-mode=cl`), Windows SDK headers/CRT (no), MinGW toolchain (no).
Consequence: an MSVC runtime POC requires the Windows machine; a macOS
cross-check can only prove the validation messages, which it now does via
unit tests.

## Technical analysis

What MSVC support would actually require:

1. **Engine payload ABI.** The shipped engine is `libpglite.a`, an `ar`
   archive of COFF objects produced by MinGW GCC against MSVCRT, including
   winpthreads and MinGW runtime pieces. MSVC's toolchain consumes COFF, so
   archives are readable, but mixing MSVCRT objects into an MSVC/UCRT link
   invites CRT duplication (`_malloc`, `_errno`, locale, stdio) and
   `__imp_*` mismatches. The current Windows payload is deliberately built
   with `MINGW64` MSVCRT (Phase 1).
2. **Source-level portability.** The in-process engine compiles the
   PostgreSQL backend with `-D__PGLITE__` and a POSIX emulation layer whose
   Windows patches (`0006`, `0007`, `0008`, `0010`, `0012`) are written
   against MinGW headers and `_WIN32` GNU conventions. Upstream PostgreSQL
   itself supports MSVC, but these pglite-specific shims would each need an
   MSVC branch and real testing.
3. **Rust side.** `super-pglite-rs-sys` would need an MSVC-specific link set
   (no `-lws2_32`-style MinGW flags; `#[link]` attributes instead) and an
   MSVC-built zlib (or the static `libz-sys` build, which works under MSVC).
4. **Verification.** Every claim above needs the Windows machine with Visual
   Studio Build Tools + MSYS2 for comparison; nothing about MSVC runtime
   behavior can be proven from macOS.

Effort estimate if pursued: **L–XL** (weeks), dominated by the engine's
Windows layer and by establishing a trustworthy MSVC link. Risk: high;
payoff: low for now, because the GNU toolchain payload is already verified
end to end (Phase 1: tests + clean-room consumer on the owner's Windows
machine) and Rust users targeting Windows almost always can use the GNU
toolchain.

## Decision and recommendation

- Keep `x86_64-pc-windows-msvc` **unsupported** for v0.3.0, with the explicit
  error above (implemented and tested).
- Keep `x86_64-pc-windows-gnullvm` **Tier 2 experimental**: LLVM-MinGW UCRT is
  a plausible future path precisely because it shares the GNU-style Windows
  headers while using LLVM/UCRT, i.e. closer to MSVC's ABI than MinGW MSVCRT.
- Revisit MSVC only if a real consumer requires it; the first step then would
  be a Windows-machine POC linking the existing archive into an MSVC Rust
  binary to measure the CRT-mixing failure modes.

## Open questions for the owner

1. Is there a concrete consumer that needs true MSVC (e.g. a Windows-only
   dependency that cannot be built under gnu)? If not, keep the status quo.
2. Is gnullvm worth promoting to Tier 1 later? It needs the Windows machine
   plus LLVM-MinGW to evaluate.

## Verified vs assumed

- Verified (this Mac): the MSVC/gnullvm/musl/generic validation messages; the
  failure of both cross-target probes before our build script; the absence of
  MSVC headers and `clang-cl` locally.
- Assumed (not verified): all statements about MSVC link behavior, CRT
  mixing, and effort estimates; they require the Windows machine.
