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

mkdir -p "$BUILD" "$PREFIX"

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
if [ "${PGLITE_SKIP_STATIC_EXT:-}" != "1" ]; then
  if [ -n "${PGLITE_OPENSSL_ROOT:-}" ] && [ -f "$PGLITE_OPENSSL_ROOT/lib/libcrypto.a" ]; then
    OPENSSL_STATIC="$PGLITE_OPENSSL_ROOT/lib/libcrypto.a"
  elif [ -f /mingw64/lib/libcrypto.a ]; then
    OPENSSL_STATIC=/mingw64/lib/libcrypto.a
  elif [ "$(uname)" = "Darwin" ] && command -v brew >/dev/null 2>&1; then
    OPENSSL_PREFIX="$(brew --prefix openssl@3 2>/dev/null || brew --prefix openssl)"
    [ -f "$OPENSSL_PREFIX/lib/libcrypto.a" ] && OPENSSL_STATIC="$OPENSSL_PREFIX/lib/libcrypto.a"
  else
    for candidate in "$("$CC" -print-file-name=libcrypto.a 2>/dev/null)" /usr/lib/*/libcrypto.a /usr/lib/libcrypto.a /usr/local/lib/libcrypto.a; do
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
    echo "save"
    echo "end"
  } | ar -M && mv -f libpglite.a "$OUT/libpglite.a")
fi

EXE=""
case "$(uname)" in MINGW*|MSYS*) EXE=".exe" ;; esac
tar -C "$PREFIX" --exclude lib/postgresql/pgxs -cf "$OUT/pglite-runtime.tar" share/postgresql lib/postgresql "bin/initdb$EXE" "bin/postgres$EXE"

ls -lh "$OUT/libpglite.a" "$OUT/pglite-runtime.tar"
