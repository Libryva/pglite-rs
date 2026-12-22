# Third-Party Notices

This repository (`super-pglite-rs`) distributes software and prebuilt native artifacts incorporating the following third-party components:

## super-pglite-rs
- **License**: MIT License (`LICENSE`)
- **Attribution**: Derived from `Midwess/pglite-rs` (Copyright (c) 2026 Midwess).

## PostgreSQL & postgres-pglite
- **Component**: Embedded PostgreSQL native engine (`postgres-pglite` fork)
- **License**: PostgreSQL License (`postgres-pglite/COPYRIGHT`)
- **Usage**: Statically linked in-process backend (`libpglite.a`) and bundled runtime executables (`initdb`, `postgres`, `pg_dump`, `pg_restore`, `libpq`, standard contrib extensions including `pgcrypto`).

## pgvector
- **Component**: Vector similarity search extension (`postgres-pglite/pglite/other_extensions/vector`)
- **License**: PostgreSQL License
- **Usage**: Native PostgreSQL extension bundled when the `pgvector` Cargo feature is enabled.

## zlib
- **Component**: Compression library (`libz-sys` static build)
- **License**: zlib License (MIT / Apache-2.0 for `libz-sys` bindings)
- **Usage**: Statically linked into `super-pglite-rs-sys` to satisfy PostgreSQL compression dependencies without requiring system zlib development headers.

## OpenSSL (optional `pgcrypto` feature)
- **Component**: OpenSSL (`libcrypto`)
- **License**: Apache License 2.0 (OpenSSL 3.x)
- **Usage**: Cryptographic backend for the `pgcrypto` extension when enabled.

## ICU (optional `icu` feature)
- **Component**: International Components for Unicode (`icu4c`)
- **License**: Unicode License v3 / ICU License
- **Usage**: Optional ICU collation provider when the `icu` Cargo feature is enabled.

---

## Verbatim License Texts

### PostgreSQL / postgres-pglite / pgvector License

```text
PostgreSQL Database Management System
(formerly known as Postgres, then as Postgres95)

Portions Copyright (c) 1996-2026, PostgreSQL Global Development Group

Portions Copyright (c) 1994, The Regents of the University of California

Permission to use, copy, modify, and distribute this software and its
documentation for any purpose, without fee, and without a written agreement
is hereby granted, provided that the above copyright notice and this
paragraph and the following two paragraphs appear in all copies.

IN NO EVENT SHALL THE UNIVERSITY OF CALIFORNIA BE LIABLE TO ANY PARTY FOR
DIRECT, INDIRECT, SPECIAL, INCIDENTAL, OR CONSEQUENTIAL DAMAGES, INCLUDING
LOST PROFITS, ARISING OUT OF THE USE OF THIS SOFTWARE AND ITS
DOCUMENTATION, EVEN IF THE UNIVERSITY OF CALIFORNIA HAS BEEN ADVISED OF THE
POSSIBILITY OF SUCH DAMAGE.

THE UNIVERSITY OF CALIFORNIA SPECIFICALLY DISCLAIMS ANY WARRANTIES,
INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY
AND FITNESS FOR A PARTICULAR PURPOSE.  THE SOFTWARE PROVIDED HEREUNDER IS
ON AN "AS IS" BASIS, AND THE UNIVERSITY OF CALIFORNIA HAS NO OBLIGATIONS TO
PROVIDE MAINTENANCE, SUPPORT, UPDATES, ENHANCEMENTS, OR MODIFICATIONS.
```

### zlib License (static `libz-sys` stock zlib)

```text
Copyright (C) 1995-2024 Jean-loup Gailly and Mark Adler

This software is provided 'as-is', without any express or implied
warranty.  In no event will the authors be held liable for any damages
arising from the use of this software.

Permission is granted to anyone to use this software for any purpose,
including commercial applications, and to alter it and redistribute it
freely, subject to the following restrictions:

1. The origin of this software must not be misrepresented; you must not
   claim that you wrote the original software. If you use this software
   in a product, an acknowledgment in the product documentation would be
   appreciated but is not required.
2. Altered source versions must be plainly marked as altered, and must not be
   misrepresented as being the original software.
3. This notice may not be removed or altered from any source distribution.
```
