#!/bin/bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SRC="$ROOT/postgres-pglite"
OUT="$ROOT/native/out"
if [ -z "${CC:-}" ]; then
  if command -v clang >/dev/null 2>&1; then
    CC=clang
  else
    CC=gcc
  fi
fi

# Cross-compile override: hosted CI builds the arm64 mac payload on an intel
# runner when the arm runner pools are unavailable.
if [ "$(uname)" = "Darwin" ] && [ -n "${PGLITE_CROSS_ARCH:-}" ]; then
  mkdir -p "$OUT"
  printf '#!/bin/bash\nexec clang -arch %s "$@"\n' "$PGLITE_CROSS_ARCH" > "$OUT/host-clang"
  chmod +x "$OUT/host-clang"
  CC="$OUT/host-clang"
  PG_CONFIGURE_EXTRA="${PG_CONFIGURE_EXTRA:-} --host=aarch64-apple-darwin"
fi

ICU_CONFIGURE="--without-icu"
ICU_ARCHIVES=""
if [ "${WITH_ICU:-}" = "1" ]; then
  OUT="$OUT/icu"
  ICU_CONFIGURE="--with-icu"
  if [ "$(uname)" = "Darwin" ] && command -v brew >/dev/null 2>&1; then
    export PKG_CONFIG_PATH="$(brew --prefix icu4c)/lib/pkgconfig:${PKG_CONFIG_PATH:-}"
  fi
  ICU_LIBDIR="$(pkg-config --variable=libdir icu-uc)"
  ICU_ARCHIVES="$ICU_LIBDIR/libicui18n.a $ICU_LIBDIR/libicuuc.a $ICU_LIBDIR/libicudata.a"
fi

BUILD="$OUT/build"
PREFIX="$OUT/install"

# Linux: build self-contained static OpenSSL + zstd (distro libcrypto.a drags
# in jitterentropy/zstd externals on some architectures; source builds keep
# the merged engine self-contained).
if [ "$(uname)" = "Linux" ] && [ ! -f "$OUT/openssl/lib/libcrypto.a" ]; then
  OV=3.5.4
  OARCH="$(uname -m)"
  case "$OARCH" in aarch64) OTARGET=linux-aarch64 ;; *) OTARGET=linux-x86_64 ;; esac
  mkdir -p "$OUT/openssl-src" "$OUT/openssl"
  curl -sSfL -o "$OUT/openssl.tar.gz" \
    "https://github.com/openssl/openssl/releases/download/openssl-$OV/openssl-$OV.tar.gz" || \
  curl -sSfL -o "$OUT/openssl.tar.gz" \
    "https://www.openssl.org/source/openssl-$OV.tar.gz" || {
    echo "FATAL: OpenSSL $OV download failed from both mirrors" >&2; exit 1;
  }
  [ "$(wc -c < "$OUT/openssl.tar.gz")" -gt 1000000 ] || { echo "FATAL: OpenSSL tarball too small" >&2; exit 1; }
  rm -rf "$OUT/openssl-src"
  mkdir -p "$OUT/openssl-src"
  tar -C "$OUT/openssl-src" --strip-components=1 -xzf "$OUT/openssl.tar.gz" || { echo "FATAL: OpenSSL tar extract failed" >&2; exit 1; }
  if ! (cd "$OUT/openssl-src" && ./Configure no-shared no-tests no-docs no-zstd \
     "$OTARGET" --prefix="$OUT/openssl" > "$OUT/openssl-configure.log" 2>&1 && \
   make -j"$(nproc)" > "$OUT/openssl-make.log" 2>&1 && make install_sw >> "$OUT/openssl-make.log" 2>&1); then
    echo "FATAL: OpenSSL source build failed; last log lines:" >&2
    tail -25 "$OUT/openssl-configure.log" "$OUT/openssl-make.log" 2>/dev/null >&2
    exit 1
  fi
  [ -f "$OUT/openssl/lib/libcrypto.a" ] || [ -f "$OUT/openssl/lib64/libcrypto.a" ] || {
    echo "FATAL: OpenSSL source build failed; libcrypto.a not found after install" >&2
    echo "--- openssl install tree:" >&2
    find "$OUT/openssl" -name "libcrypto*" 2>/dev/null | head -5 >&2
    echo "--- configure log tail:" >&2
    tail -8 "$OUT/openssl-configure.log" 2>/dev/null >&2
    echo "--- make log tail:" >&2
    tail -12 "$OUT/openssl-make.log" 2>/dev/null >&2
    exit 1
  }
fi
ZSTD_STATIC=""
if [ "$(uname)" = "Linux" ]; then
  if [ ! -f "$OUT/zstd/lib/libzstd.a" ]; then
    ZV=1.5.7
    mkdir -p "$OUT/zstd-src" "$OUT/zstd/lib"
    curl -sSL -o "$OUT/zstd.tar.gz" \
      "https://github.com/facebook/zstd/releases/download/v$ZV/zstd-$ZV.tar.gz"
    tar -C "$OUT/zstd-src" --strip-components=1 -xzf "$OUT/zstd.tar.gz"
    (cd "$OUT/zstd-src/lib" && make -j"$(nproc)" libzstd.a > /dev/null 2>&1) || true
    cp "$OUT/zstd-src/lib/libzstd.a" "$OUT/zstd/lib/libzstd.a" 2>/dev/null || true
  fi
  [ -f "$OUT/zstd/lib/libzstd.a" ] && ZSTD_STATIC="$OUT/zstd/lib/libzstd.a"
fi

# Cross-compile: build a matching-arch OpenSSL on a different-arch mac host.
if [ "$(uname)" = "Darwin" ] && [ -n "${PGLITE_CROSS_ARCH:-}" ] && [ ! -f "$OUT/openssl/lib/libcrypto.a" ]; then
  mkdir -p "$OUT/openssl-src" "$OUT/openssl"
  curl -sSfL -o "$OUT/openssl.tar.gz" "https://github.com/openssl/openssl/releases/download/openssl-3.5.4/openssl-3.5.4.tar.gz" || { echo "FATAL: OpenSSL download failed" >&2; exit 1; }
  rm -rf "$OUT/openssl-src" && mkdir -p "$OUT/openssl-src"
  tar -C "$OUT/openssl-src" --strip-components=1 -xzf "$OUT/openssl.tar.gz" || { echo "FATAL: OpenSSL tar extract failed" >&2; exit 1; }
  (cd "$OUT/openssl-src" && CC="clang -arch $PGLITE_CROSS_ARCH" ./Configure "darwin64-$PGLITE_CROSS_ARCH" no-shared no-tests no-docs --prefix="$OUT/openssl" > "$OUT/openssl-configure.log" 2>&1 && make -j8 > "$OUT/openssl-make.log" 2>&1 && make install_sw >> "$OUT/openssl-make.log" 2>&1) || { echo "FATAL: cross OpenSSL build failed" >&2; tail -15 "$OUT/openssl-configure.log" "$OUT/openssl-make.log" 2>/dev/null >&2; exit 1; }
fi

mkdir -p "$BUILD" "$PREFIX"

tip_patch="$(printf '%s\n' "$ROOT"/native/patches/*.patch | tail -n 1)"
if git -C "$SRC" diff --quiet && git -C "$SRC" diff --cached --quiet && git -C "$SRC" apply --check -R "$tip_patch" 2>/dev/null; then
  echo "vendored engine source already carries the patch series; skipping"
else
for p in "$ROOT"/native/patches/*.patch; do
  if git -C "$SRC" apply --check "$p" 2>/dev/null; then
    git -C "$SRC" apply "$p"
  elif git -C "$SRC" apply --check -R "$p" 2>/dev/null; then
    echo "patch already applied: $p"
  elif [ -n "${GITHUB_ACTIONS:-}" ]; then
    echo "FATAL: patch does not apply: $p" >&2
    exit 1
  else
    echo "WARNING: patch does not apply cleanly (assuming already applied): $p" >&2
  fi
done
fi

# A build tree restored from an engine cache saved under a different
# checkout path (repository renames move the CI workspace) carries a
# dangling generated symlink; make fails on it before configure is
# consulted, so discard the tree and reconfigure.
if [ -h "$BUILD/src/Makefile.port" ] && [ ! -e "$BUILD/src/Makefile.port" ]; then
  echo "engine build tree is from another checkout path; discarding and reconfiguring"
  rm -rf "$BUILD"
fi

PGLITEC_COMPAT="-include stdlib.h -include stdbool.h"
if [ "$(uname)" = "Darwin" ]; then
  PGLITEC_COMPAT="$PGLITEC_COMPAT -D__key=_key"
fi

"$CC" -O2 -fPIC $PGLITEC_COMPAT -Dexit=pgl_native_exit -c "$SRC/pglite/src/pglitec/pglitec.c" -o "$OUT/pglitec.o"
"$CC" -O2 -fPIC -I"$ROOT/native" -c "$ROOT/native/pglite_native.c" -o "$OUT/pglite_native.o"
"$CC" -O2 -fPIC -I"$ROOT/native" -c "$ROOT/native/pglite_reset.c" -o "$OUT/pglite_reset.o"
"$CC" -O2 -fPIC -I"$ROOT/native" -c "$ROOT/native/pglite_static_ext.c" -o "$OUT/pglite_static_ext.o"

if [ ! -f "$BUILD/config.status" ]; then
  (cd "$BUILD" && "$SRC/configure" \
    --prefix="$PREFIX" \
    "$ICU_CONFIGURE" \
    --without-readline \
    --with-zlib \
    ${PG_CONFIGURE_EXTRA:-} \
    CFLAGS="-O2 -fPIC")
fi

PGLITE_DEFS="-D__PGLITE__ -U_FORTIFY_SOURCE \
-Dsystem=pgl_system -Dpopen=pgl_popen -Dpclose=pgl_pclose \
-Dgeteuid=pgl_geteuid -Dgetuid=pgl_getuid -Dgetpwuid=pgl_getpwuid \
-Dexit=pgl_exit \
-Dmunmap=pgl_munmap \
-Dfcntl=pgl_fcntl \
-Datexit=pgl_atexit \
-Dsetsockopt=pgl_setsockopt -Dgetsockopt=pgl_getsockopt -Dgetsockname=pgl_getsockname \
-Drecv=pgl_recv -Dsend=pgl_send -Dconnect=pgl_connect \
-Dpoll=pgl_poll \
-Dshmget=pgl_shmget -Dshmat=pgl_shmat -Dshmdt=pgl_shmdt -Dshmctl=pgl_shmctl \
-Dlongjmp=pgl_longjmp -Dsiglongjmp=pgl_siglongjmp \
-Dsetitimer=pgl_native_setitimer"

NPROC="$( (command -v nproc >/dev/null 2>&1 && nproc) || sysctl -n hw.ncpu )"

LINK_OBJS="$OUT/pglitec.o $OUT/pglite_native.o"

SL_FLAGS=""
if [ "$(uname)" = "Darwin" ]; then
  SL_FLAGS="-Wl,-undefined,dynamic_lookup"
fi
case "$(uname)" in MINGW*|MSYS*) SL_FLAGS="$LINK_OBJS -lws2_32" ;; esac

PG_MAKE="${MAKE:-make}"
rm -f "$BUILD/src/backend/main/main.o" "$BUILD/src/backend/main/objfiles.txt" "$BUILD/src/bin/initdb/initdb.o" "$BUILD/src/backend/postgres"
"$PG_MAKE" -C "$BUILD" -j"$NPROC" COPT="$PGLITE_DEFS" LDFLAGS_EX="$LINK_OBJS" LDFLAGS_SL="$SL_FLAGS"
"$PG_MAKE" -C "$BUILD" install COPT="$PGLITE_DEFS" LDFLAGS_EX="$LINK_OBJS" LDFLAGS_SL="$SL_FLAGS"

rm -f "$BUILD/src/backend/main/main.o"
"$PG_MAKE" -C "$BUILD/src/backend/main" main.o COPT="$PGLITE_DEFS -Dmain=pgl_backend_main"

STATIC_PLPGSQL_DIR="$OUT/static_plpgsql"
rm -rf "$STATIC_PLPGSQL_DIR"
mkdir -p "$STATIC_PLPGSQL_DIR"
PLPGSQL_CPPFLAGS="-I$BUILD/src/pl/plpgsql/src -I$SRC/src/pl/plpgsql/src -I$BUILD/src/include -I$SRC/src/include"
case "$(uname)" in
  MINGW*|MSYS*)
    PLPGSQL_CPPFLAGS="$PLPGSQL_CPPFLAGS -I$SRC/src/include/port/win32 -DWIN32_STACK_RLIMIT=4194304 -DBUILDING_DLL"
    ;;
esac
for f in pl_comp.c pl_exec.c pl_funcs.c pl_gram.c pl_handler.c pl_scanner.c; do
  src_c="$SRC/src/pl/plpgsql/src/$f"
  [ -f "$BUILD/src/pl/plpgsql/src/$f" ] && src_c="$BUILD/src/pl/plpgsql/src/$f"
  "$CC" -O2 -fPIC $PLPGSQL_CPPFLAGS $PGLITE_DEFS \
    -DPg_magic_func=pgl_plpgsql_Pg_magic_func -D_PG_init=pgl_plpgsql_PG_init \
    -c "$src_c" -o "$STATIC_PLPGSQL_DIR/${f%.c}.o"
done

STATIC_EXT_OBJS=""
STATIC_EXT_ARCHIVE_OBJS=""
OPENSSL_STATIC=""

# Cross-compile: provide a host-executable pg_config stub (the installed one
# targets the payload arch and cannot run on this host); PGXS make reads its
# values from the generated Makefile.global text instead.
if [ "$(uname)" = "Darwin" ] && [ -n "${PGLITE_CROSS_ARCH:-}" ]; then
  STUB="$OUT/host_pg_config"
  MG="$BUILD/src/Makefile.global"
  {
    echo '#!/bin/bash'
    echo "P=\"$PREFIX\""
    echo "MG=\"$MG\""
    echo 'gv() { grep -E "^$1 =\\?" "$MG" 2>/dev/null | head -1 | sed "s/^$1 = //"; }'
    echo 'case "${1:-}" in'
    echo '  --version) echo "PostgreSQL 18.7" ;;'
    echo '  --configure) echo "cross" ;;'
    echo '  --cc) gv CC ;;'
    echo '  --cppflags) gv CPPFLAGS ;;'
    echo '  --cflags) gv CFLAGS ;;'
    echo '  --ldflags) gv LDFLAGS ;;'
    echo '  --ldflags_sl) gv LDFLAGS_SL ;;'
    echo '  --libs) gv LIBS ;;'
    echo '  --bindir) echo "$P/bin" ;;'
    echo '  --sharedir) echo "$P/share" ;;'
    echo '  --sysconfdir) echo "$P/etc" ;;'
    echo '  --pkglibdir) echo "$P/lib" ;;'
    echo '  --includedir) echo "$P/include" ;;'
    echo '  --includedir-server) echo "$P/include/server" ;;'
    echo '  --datadir) echo "$P/share" ;;'
    echo '  --localedir) echo "$P/share/locale" ;;'
    echo '  --mandir) echo "$P/share/man" ;;'
    echo '  --docdir) echo "$P/share/doc" ;;'
    echo '  --pgxs) echo "$P/lib/pgxs/src/Makefile.global" ;;'
    echo '  *) ;;'
    echo 'esac'
  } > "$STUB"
  chmod +x "$STUB"
  export PG_CONFIG_OVERRIDE="$STUB"
fi
if [ "${PGLITE_SKIP_STATIC_EXT:-}" != "1" ]; then
  if [ -n "${PGLITE_OPENSSL_ROOT:-}" ] && [ -f "$PGLITE_OPENSSL_ROOT/lib/libcrypto.a" ]; then
    OPENSSL_STATIC="$PGLITE_OPENSSL_ROOT/lib/libcrypto.a"
  elif [ -f /mingw64/lib/libcrypto.a ]; then
    OPENSSL_STATIC=/mingw64/lib/libcrypto.a
  elif [ "$(uname)" = "Darwin" ] && [ -n "${PGLITE_CROSS_ARCH:-}" ]; then
    OPENSSL_STATIC="$OUT/openssl/lib/libcrypto.a"
    OPENSSL_PREFIX="$OUT/openssl"
  elif [ "$(uname)" = "Darwin" ] && command -v brew >/dev/null 2>&1; then
    OPENSSL_PREFIX="$(brew --prefix openssl@3 2>/dev/null || brew --prefix openssl)"
    [ -f "$OPENSSL_PREFIX/lib/libcrypto.a" ] && OPENSSL_STATIC="$OPENSSL_PREFIX/lib/libcrypto.a"
  else
    for candidate in "$OUT/openssl/lib/libcrypto.a" "$OUT/openssl/lib64/libcrypto.a" "$("$CC" -print-file-name=libcrypto.a 2>/dev/null)" /usr/lib/*/libcrypto.a /usr/lib/libcrypto.a /usr/local/lib/libcrypto.a; do
      if [ -n "$candidate" ] && [ -f "$candidate" ]; then
        OPENSSL_STATIC="$candidate"
        break
      fi
    done
  fi
  if [ -z "$OPENSSL_STATIC" ]; then
    echo "FATAL: static libcrypto.a not found (required by statically linked pgcrypto); install OpenSSL development files, point PGLITE_OPENSSL_ROOT at a prefix with include/ and lib/, or set PGLITE_SKIP_STATIC_EXT=1" >&2
    exit 1
  fi
  if [ -n "${PGLITE_OPENSSL_ROOT:-}" ]; then
    OPENSSL_PREFIX="$PGLITE_OPENSSL_ROOT"
  elif [ "$(uname)" = "Darwin" ]; then
    OPENSSL_PREFIX="$(brew --prefix openssl@3 2>/dev/null || brew --prefix openssl)"
  elif [ -n "${OPENSSL_STATIC:-}" ]; then
    OPENSSL_PREFIX="$(dirname "$(dirname "$OPENSSL_STATIC")")"
  fi
  if [ -n "${OPENSSL_PREFIX:-}" ] && [ "$(uname)" != "Darwin" ]; then
    PG_CONFIGURE_EXTRA="${PG_CONFIGURE_EXTRA:-} --with-includes=$OPENSSL_PREFIX/include --with-libs=$OPENSSL_PREFIX/lib"
  fi
  "$ROOT/native/build-extensions.sh" pgcrypto pgvector pg_trgm unaccent
  "$ROOT/native/build-extensions.sh" --static pgcrypto pgvector pg_trgm unaccent
  "$ROOT/native/gen_static_ext_registry.sh" "$OUT/pglite_static_ext_generated.c" \
    "pgcrypto:$SRC/contrib/pgcrypto" \
    "vector:$SRC/pglite/other_extensions/vector" \
    "pg_trgm:$SRC/contrib/pg_trgm" \
    "unaccent:$SRC/contrib/unaccent"
  "$CC" -O2 -fPIC -c "$OUT/pglite_static_ext_generated.c" -o "$OUT/pglite_static_ext_generated.o"
  STATIC_EXT_OBJS="$(find "$SRC/contrib/pgcrypto" "$SRC/pglite/other_extensions/vector" "$SRC/contrib/pg_trgm" "$SRC/contrib/unaccent" -name '*.o' ! -name 'win32ver.o' | sort)"
  STATIC_EXT_ARCHIVE_OBJS="$OUT/pglite_static_ext_generated.o $STATIC_EXT_OBJS"
fi

BACKEND_OBJS="$(cd "$BUILD" && cat $(find src/backend src/timezone -name objfiles.txt) | tr ' ' '\n' | sed '/^$/d' | sort -u)"

if [ "$(uname)" = "Darwin" ]; then
  (cd "$BUILD" && libtool -static -o "$OUT/libpglite.a" $BACKEND_OBJS \
    src/common/libpgcommon_srv.a src/port/libpgport_srv.a \
    "$OUT/pglitec.o" "$OUT/pglite_native.o" "$OUT/pglite_reset.o" \
    "$OUT/pglite_static_ext.o" "$STATIC_PLPGSQL_DIR"/*.o $STATIC_EXT_ARCHIVE_OBJS $OPENSSL_STATIC $ICU_ARCHIVES)
else
  (cd "$BUILD" && {
    echo "create libpglite.a"
    for o in $BACKEND_OBJS; do echo "addmod $o"; done
    echo "addlib src/common/libpgcommon_srv.a"
    echo "addlib src/port/libpgport_srv.a"
    case "$(uname)" in MINGW*|MSYS*) echo "delete getopt_srv.o getopt_long_srv.o" ;; esac
    echo "addmod ../pglitec.o"; echo "addmod ../pglite_native.o"; echo "addmod ../pglite_reset.o"
    echo "addmod ../pglite_static_ext.o"
    for o in ../static_plpgsql/*.o; do echo "addmod $o"; done
    for o in $STATIC_EXT_ARCHIVE_OBJS; do
      if command -v cygpath >/dev/null 2>&1; then o="$(cygpath -m "$o")"; fi
      echo "addmod $o"
    done
    if [ -n "$OPENSSL_STATIC" ]; then
      if command -v cygpath >/dev/null 2>&1; then OPENSSL_STATIC="$(cygpath -m "$OPENSSL_STATIC")"; fi
      echo "addlib $OPENSSL_STATIC"
    fi
    for a in $ICU_ARCHIVES; do
      if command -v cygpath >/dev/null 2>&1; then a="$(cygpath -m "$a")"; fi
      echo "addlib $a"
    done
    [ -n "$ZSTD_STATIC" ] && echo "addlib $ZSTD_STATIC"
    echo "save"
    echo "end"
  } | ar -M && mv -f libpglite.a "$OUT/libpglite.a")
  # Distro static libcrypto drags in the jitterentropy entropy source; drop
  # that member so the merged engine stays self-contained (OpenSSL falls back
  # to its remaining entropy sources).
  ar d "$OUT/libpglite.a" libdefault-lib-seed_src_jitter.o 2>/dev/null || true
fi

EXE=""
case "$(uname)" in MINGW*|MSYS*) EXE=".exe" ;; esac
tar -C "$PREFIX" --exclude lib/postgresql/pgxs -cf "$OUT/pglite-runtime.tar" share/postgresql lib/postgresql "bin/initdb$EXE" "bin/postgres$EXE"

ls -lh "$OUT/libpglite.a" "$OUT/pglite-runtime.tar"
