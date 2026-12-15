# Security Verification — super-pglite-rs v0.3.0

## Tracked Security Controls

1. **FFI & Memory Safety**: Pending Phase 4 audit (`catch_unwind` at `extern "C"` callbacks, pointer/length checks, `CString` panic removal, poison state).
2. **Gateway & Multi-Process Authentication**: Pending Phase 7/9 (loopback-only bind, generated SCRAM-SHA-256 credentials, credential redaction, zero trust auth on TCP).
3. **Runtime Extraction & Cache Integrity**: Pending Phase 8/13 (pinned SHA-256 hashes in build scripts, cache verification before reuse, atomic staging, path-traversal protection).
4. **Backup/Restore Archive Safety**: Pending Phase 10 (SHA-256 manifest, empty-dir staging, rejection of `..`, absolute paths, symlinks, hardlinks).
5. **CI/CD Supply Chain**: Pending Phase 15 (SHA-pinned GitHub Actions, minimal workflow permissions, no untrusted PR access to publishing tokens).
