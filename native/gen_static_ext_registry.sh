#!/bin/bash
set -euo pipefail

# usage: gen_static_ext_registry.sh <output.c> <regname>:<objdir> [...]
# Emits C registration tables for statically linked extensions from the
# defined symbols (pg_finfo_*, *_Pg_magic_func, *_PG_init) of their objects.

out="$1"
shift
: > "$out"
echo 'extern void pgl_register_static_ext(const char *name, const char *const *symbol_names, void *const *symbol_addrs, int nsyms);' >> "$out"

for entry in "$@"; do
  regname="${entry%%:*}"
  objdir="${entry#*:}"
  pairs="$(mktemp)"

  find "$objdir" -name '*.o' -exec nm -g --defined-only {} + 2>/dev/null | awk '
    { name = $NF; sub(/^_/, "", name); names[name] = 1 }
    END {
      for (n in names) {
        if (n ~ /^pg_finfo_/) {
          print n "\t" n
          plain = substr(n, 10)
          if (plain in names) print plain "\t" plain
        } else if (n ~ /Pg_magic_func$/) {
          print "Pg_magic_func\t" n
        } else if (n ~ /(^|_)PG_init$/) {
          print "_PG_init\t" n
        }
      } }' | sort -u > "$pairs"

  if [ ! -s "$pairs" ]; then
    echo "gen_static_ext_registry: no registration symbols found under $objdir" >&2
    exit 1
  fi

  while IFS="$(printf '\t')" read -r _key extern_name; do
    echo "extern void $extern_name(void);" >> "$out"
  done < "$pairs"

  {
    echo "static const char *const ${regname}_symbol_names[] = {"
    while IFS="$(printf '\t')" read -r key _extern_name; do
      printf '  "%s",\n' "$key"
    done < "$pairs"
    echo "};"
    echo "static void *const ${regname}_symbol_addrs[] = {"
    while IFS="$(printf '\t')" read -r _key extern_name; do
      printf '  (void *)%s,\n' "$extern_name"
    done < "$pairs"
    echo "};"
    count="$(wc -l < "$pairs" | tr -d ' ')"
    echo "__attribute__((constructor)) static void pgl_register_${regname}(void) {"
    echo "  pgl_register_static_ext(\"$regname\", ${regname}_symbol_names, ${regname}_symbol_addrs, $count);"
    echo "}"
  } >> "$out"

  rm -f "$pairs"
done
