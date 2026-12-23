#!/bin/bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SRC="$ROOT/postgres-pglite"
OUT="$ROOT/native/out"
PREFIX="$OUT/install"
PG_CONFIG="${PG_CONFIG_OVERRIDE:-$PREFIX/bin/pg_config}"
TARGET="${TARGET:-$(rustc -vV 2>/dev/null | sed -n 's/host: //p')}"

STATIC_EXT=0
if [ "${1:-}" = "--static" ]; then
  STATIC_EXT=1
  shift
fi

if [ -n "${PGLITE_OPENSSL_ROOT:-}" ] && [ -d "$PGLITE_OPENSSL_ROOT/include" ]; then
  OPENSSL_PREFIX="$PGLITE_OPENSSL_ROOT"
elif [ "$(uname)" = "Darwin" ] && command -v brew >/dev/null 2>&1; then
  OPENSSL_PREFIX="$(brew --prefix openssl@3 2>/dev/null || brew --prefix openssl)"
elif [ -d /mingw64/include/openssl ]; then
  EXT_CPPFLAGS="-I/mingw64/include"
  EXT_LDFLAGS="-L/mingw64/lib"
else
  EXT_CPPFLAGS=""
  EXT_LDFLAGS=""
fi
if [ -n "${OPENSSL_PREFIX:-}" ]; then
  export PKG_CONFIG_PATH="$OPENSSL_PREFIX/lib/pkgconfig:${PKG_CONFIG_PATH:-}"
  EXT_CPPFLAGS="-I$OPENSSL_PREFIX/include"
  EXT_LDFLAGS="-L$OPENSSL_PREFIX/lib"
fi

sha256_of() {
  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  elif command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    openssl dgst -sha256 "$1" | awk '{print $NF}'
  fi
}

ensure_win32ver_rc() {
  local dir="$1"
  case "$(uname)" in
    MINGW*|MSYS*)
      if [ ! -f "$dir/win32ver.rc" ]; then
        local mod
        mod="$(basename "$dir")"
        sed -e "s;FILEDESC;\"$mod - PostgreSQL extension\";" \
            -e 's;VFT_APP;VFT_DLL;' \
            -e 's;_ICO_;;' \
            -e "s;_INTERNAL_NAME_;\"$mod\";" \
            -e "s;_ORIGINAL_NAME_;\"$mod.dll\";" \
          "$SRC/src/port/win32ver.rc" > "$dir/win32ver.rc"
        fi
        if [ ! -f "$dir/pg_config.h" ]; then
          for cand in "$ROOT/native/out/build/src/include/pg_config.h" \
            "$PREFIX/include/postgresql/server/pg_config.h" \
            "$PREFIX/include/postgresql/pg_config.h"; do
            if [ -f "$cand" ]; then
              cp "$cand" "$dir/pg_config.h"
              break
            fi
          done
        fi
      ;;
  esac
}

build_ext() {
  name="$1"
  dir="$2"
  staging="$OUT/ext-staging-$name"
  rm -rf "$staging"
  mkdir -p "$staging/lib/postgresql" "$staging/share/postgresql/extension"

  extra_ldflags_sl=""
  if [ "$name" = "pgcrypto" ]; then
    extra_ldflags_sl="$EXT_LDFLAGS -lcrypto"
  fi

  ensure_win32ver_rc "$dir"
  make -C "$dir" clean USE_PGXS=1 PG_CONFIG="$PG_CONFIG" >/dev/null 2>&1 || true
  make -C "$dir" USE_PGXS=1 PG_CONFIG="$PG_CONFIG" \
    PG_CPPFLAGS="$EXT_CPPFLAGS" LDFLAGS_SL="$extra_ldflags_sl" -j
  make -C "$dir" USE_PGXS=1 PG_CONFIG="$PG_CONFIG" \
    PG_CPPFLAGS="$EXT_CPPFLAGS" LDFLAGS_SL="$extra_ldflags_sl" install

  local mod
  mod="$(basename "$dir")"
  local libname="$mod.so"
  case "$(uname)" in
    MINGW*|MSYS*) libname="$mod.dll" ;;
    Darwin*) libname="$mod.dylib" ;;
  esac
  cp "$PREFIX/lib/postgresql/$libname" "$staging/lib/postgresql/"
  if [ -f "$PREFIX/lib/postgresql/lib$mod.a" ]; then
    cp "$PREFIX/lib/postgresql/lib$mod.a" "$staging/lib/postgresql/"
  fi
  cp "$PREFIX/share/postgresql/extension/$mod.control" "$staging/share/postgresql/extension/"
  cp "$PREFIX"/share/postgresql/extension/"$mod"--*.sql "$staging/share/postgresql/extension/"

  (cd "$staging" && tar czf "$OUT/pglite-ext-$name-$TARGET.tar.gz" .)
  sha256_of "$OUT/pglite-ext-$name-$TARGET.tar.gz" \
    > "$OUT/pglite-ext-$name-$TARGET.tar.gz.sha256"
  rm -rf "$staging"
  ls -lh "$OUT/pglite-ext-$name-$TARGET.tar.gz"
}

build_ext_static() {
  name="$1"
  dir="$2"
  prefix="$3"

  extra_ldflags_sl=""
  if [ "$name" = "pgcrypto" ]; then
    extra_ldflags_sl="$EXT_LDFLAGS -lcrypto"
  fi

  local dll_define=""
  case "$(uname)" in
    MINGW*|MSYS*) dll_define="-DBUILDING_DLL" ;;
  esac

  ensure_win32ver_rc "$dir"
  make -C "$dir" clean USE_PGXS=1 PG_CONFIG="$PG_CONFIG" >/dev/null 2>&1 || true
  if [ -n "$dll_define" ]; then
    make -C "$dir" USE_PGXS=1 PG_CONFIG="$PG_CONFIG" \
      PG_CPPFLAGS="$EXT_CPPFLAGS $dll_define -DPg_magic_func=${prefix}_Pg_magic_func -D_PG_init=${prefix}_PG_init" \
      LDFLAGS="-Wl,--enable-auto-import -Wl,--allow-multiple-definition" \
      LDFLAGS_SL="$extra_ldflags_sl" -j
  else
    make -C "$dir" USE_PGXS=1 PG_CONFIG="$PG_CONFIG" \
      PG_CPPFLAGS="$EXT_CPPFLAGS -DPg_magic_func=${prefix}_Pg_magic_func -D_PG_init=${prefix}_PG_init" \
      LDFLAGS_SL="$extra_ldflags_sl" -j
  fi
}

for name in "$@"; do
  dir=""
  prefix="$name"
  case "$name" in
    pgcrypto)
      dir="$SRC/contrib/pgcrypto"
      ;;
    pgvector)
      git -C "$SRC" submodule update --init pglite/other_extensions/vector
      dir="$SRC/pglite/other_extensions/vector"
      prefix="vector"
      ;;
    pg_trgm)
      dir="$SRC/contrib/pg_trgm"
      ;;
    unaccent)
      dir="$SRC/contrib/unaccent"
      ;;
    *)
      echo "unknown extension: $name" >&2
      exit 1
      ;;
  esac

  if [ "$STATIC_EXT" = 1 ]; then
    build_ext_static "$name" "$dir" "$prefix"
  else
    build_ext "$name" "$dir"
  fi
done
