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
src_commit=$(value_of 'const PG_SOURCE_COMMIT' crates/pglite-sys/build.rs || true)
base_short=$(printf '%s' "$src_commit" | cut -c1-10)
if [ -n "$sys_tag" ] && [ -n "$base_short" ] && printf '%s' "$sys_tag" | grep -q "$base_short"; then
  echo "ok   ENGINE_TAG names the pinned base commit ($sys_tag)"
else
  echo "FAIL ENGINE_TAG '$sys_tag' does not name base commit '$base_short'"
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
base_known=0
if [ -n "$src_commit" ] && git -C postgres-pglite cat-file -e "$src_commit^{commit}" 2>/dev/null; then
  base_known=1
fi
if [ -n "$gitlink" ] && [ "$src_commit" = "$gitlink" ]; then
  echo "ok   PG_SOURCE_COMMIT matches the submodule gitlink"
elif [ "$base_known" = 1 ] && git -C postgres-pglite merge-base --is-ancestor "$src_commit" "$gitlink" 2>/dev/null; then
  echo "ok   PG_SOURCE_COMMIT is the base of the forked submodule gitlink"
elif [ -n "$gitlink" ] && [ -n "$src_commit" ] && [ "$base_known" = 0 ]; then
  echo "skip base commit absent from the submodule clone (shallow clone?); pin ancestry not checkable"
else
  echo "FAIL PG_SOURCE_COMMIT '$src_commit' is not the gitlink or its ancestor ('$gitlink')"
  fail=1
fi

sub_head=$(git -C postgres-pglite rev-parse HEAD 2>/dev/null || true)
if [ -z "$sub_head" ]; then
  echo "skip submodule worktree not initialized"
else
  check "submodule HEAD matches the gitlink" test "$sub_head" = "$gitlink"
  patched=$(cat native/patches/*.patch | sed -n 's|^+++ b/||p' | sort -u)
  modified=$(git -C postgres-pglite diff --name-only | sort -u)
  if git -C postgres-pglite merge-base --is-ancestor "$src_commit" "$sub_head" 2>/dev/null; then
    committed=$(git -C postgres-pglite diff --name-only "$src_commit..$sub_head" | sort -u)
    modified=$(printf '%s\n%s\n' "$modified" "$committed" | grep -v '^$' | sort -u || true)
  fi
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
