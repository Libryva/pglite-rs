#!/bin/bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

fail=0
check() {
  local label="$1"
  shift
  if "$@" >/dev/null 2>&1; then
    echo "ok   $label"
  else
    echo "FAIL $label"
    fail=1
  fi
}

value_of() {
  local pattern="$1" file="$2"
  grep -m1 "$pattern" "$file" | sed 's/.*"\(.*\)".*/\1/'
}

sys_tag=$(value_of 'const ENGINE_TAG' crates/pglite-sys/build.rs || true)
gitlink_early=$(git ls-tree HEAD postgres-pglite | awk '{print $3}')
short_commit=$(printf '%s' "$gitlink_early" | cut -c1-10)
if [ -n "$sys_tag" ] && [ -n "$short_commit" ] && printf '%s' "$sys_tag" | grep -q "$short_commit"; then
  echo "ok   ENGINE_TAG names the pinned engine commit ($sys_tag)"
else
  echo "FAIL ENGINE_TAG '$sys_tag' does not name gitlink '$short_commit'"
  fail=1
fi

pg_version=$(value_of 'const PG_VERSION' crates/pglite-sys/build.rs || true)
pg_major=$(value_of 'const PG_MAJOR' crates/pglite-sys/build.rs || true)
if [ -n "$pg_major" ] && [ "${pg_version%%.*}" = "$pg_major" ]; then
  echo "ok   PG_MAJOR agrees with PG_VERSION ($pg_major)"
else
  echo "FAIL PG_MAJOR '$pg_major' vs PG_VERSION '$pg_version'"
  fail=1
fi

src_version=""
if [ -f postgres-pglite/configure ]; then
  src_version=$(grep -m1 "PACKAGE_VERSION='" postgres-pglite/configure | sed "s/.*PACKAGE_VERSION='\([^']*\)'.*/\1/")
fi
if [ -n "$src_version" ] && [ "$pg_version" = "$src_version" ]; then
  echo "ok   PG_VERSION matches the engine source ($pg_version)"
else
  echo "FAIL PG_VERSION '$pg_version' vs engine source '$src_version'"
  fail=1
fi

gitlink=$(git ls-tree HEAD postgres-pglite | awk '{print $3}')
src_commit=$(value_of 'const PG_SOURCE_COMMIT' crates/pglite-sys/build.rs || true)
if [ -n "$gitlink" ] && [ "$src_commit" = "$gitlink" ]; then
  echo "ok   PG_SOURCE_COMMIT matches the submodule gitlink"
else
  echo "FAIL PG_SOURCE_COMMIT '$src_commit' vs gitlink '$gitlink'"
  fail=1
fi

sub_head=$(git -C postgres-pglite rev-parse HEAD 2>/dev/null || true)
if [ -z "$sub_head" ]; then
  echo "skip submodule worktree not initialized"
else
  check "submodule HEAD matches the gitlink" test "$sub_head" = "$gitlink"
  patched=$(cat native/patches/*.patch | sed -n 's|^+++ b/||p' | sort -u)
  modified=$(git -C postgres-pglite diff --name-only | sort -u)
  unexpected=$(comm -13 <(printf '%s\n' "$patched") <(printf '%s\n' "$modified") | grep -v '^$' || true)
  if [ -z "$unexpected" ]; then
    echo "ok   submodule changes are exactly the applied native patches"
  else
    echo "FAIL submodule has changes outside the patch set:"
    echo "$unexpected"
    fail=1
  fi
fi

check "Cargo.lock resolves with --locked" cargo metadata --locked --no-deps --format-version 1

unpinned=$(grep -rh "uses:" .github/workflows/ 2>/dev/null | grep -vE '@[0-9a-f]{40}( |$)' || true)
if [ -z "$unpinned" ]; then
  echo "ok   every workflow action is pinned to a commit SHA"
else
  echo "FAIL unpinned workflow actions:"
  echo "$unpinned"
  fail=1
fi

if [ "$fail" -ne 0 ]; then
  echo "check-pins: FAILED"
  exit 1
fi
echo "check-pins: all pins verified"
