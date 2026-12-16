#!/bin/bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
OUT="${1:-$ROOT/SBOM.cdx.json}"

meta="$(mktemp)"
trap 'rm -f "$meta"' EXIT
cargo metadata --format-version 1 --locked > "$meta"

python3 - "$meta" "$OUT" "$ROOT" <<'PY'
import datetime
import json
import os
import platform
import subprocess
import sys

meta_path, out_path, root = sys.argv[1], sys.argv[2], sys.argv[3]
meta = json.load(open(meta_path))
workspace_version = next(
    p["version"] for p in meta["packages"] if p["name"] == "super-pglite-rs"
)


def run(*cmd, default="unknown"):
    try:
        return subprocess.run(cmd, capture_output=True, text=True, check=True).stdout.strip()
    except Exception:
        return default


def cargo_component(pkg):
    license_text = pkg.get("license") or "NOASSERTION"
    return {
        "type": "library",
        "bom-ref": f"pkg:cargo/{pkg['name']}@{pkg['version']}",
        "name": pkg["name"],
        "version": pkg["version"],
        "purl": f"pkg:cargo/{pkg['name']}@{pkg['version']}",
        "licenses": [{"license": {"name": license_text}}],
    }


def native_component(name, version, license_text, purl=None):
    component = {
        "type": "library",
        "bom-ref": f"pkg:generic/{name}@{version}",
        "name": name,
        "version": version,
        "licenses": [{"license": {"name": license_text}}],
    }
    if purl:
        component["purl"] = purl
    return component


components = [cargo_component(p) for p in sorted(meta["packages"], key=lambda p: (p["name"], p["version"]))]

pg_version = "unknown"
configure = os.path.join(root, "postgres-pglite", "configure")
if os.path.exists(configure):
    for line in open(configure, encoding="utf-8", errors="replace"):
        if "PACKAGE_VERSION='" in line:
            pg_version = line.split("PACKAGE_VERSION='")[1].split("'")[0]
            break
pg_commit = run("git", "-C", os.path.join(root, "postgres-pglite"), "rev-parse", "HEAD")
components.append(
    native_component(
        "postgresql",
        pg_version,
        "PostgreSQL",
        f"pkg:generic/postgresql@{pg_version}?vcs_url=git+https://github.com/electric-sql/postgres-pglite.git@{pg_commit}",
    )
)
def resolve_openssl():
    brew = run("brew", "--prefix", "openssl@3", default="")
    header = os.path.join(brew, "include", "openssl", "opensslv.h") if brew else ""
    if header and os.path.exists(header):
        for line in open(header, encoding="utf-8", errors="replace"):
            if "OPENSSL_VERSION_STR" in line and '"' in line:
                return line.split('"')[1]
    version = run("pkg-config", "--modversion", "openssl", default="")
    if version:
        return version
    cli = run("openssl", "version", default="")
    return cli.split(" ")[1] if cli else "unknown"


openssl_version = resolve_openssl()
components.append(native_component("openssl", openssl_version, "Apache-2.0"))
components.append(native_component("zlib", "system", "Zlib"))
components.append(
    native_component("pgvector", "bundled", "PostgreSQL", "pkg:generic/pgvector")
)
for ext in ("pgcrypto", "pg_trgm", "unaccent", "plpgsql"):
    components.append(native_component(ext, pg_version, "PostgreSQL", f"pkg:generic/postgresql-extension/{ext}"))
rustc_version = run("rustc", "-vV").split("\n")[0].replace("rustc ", "")
components.append(native_component("rust-toolchain", rustc_version or "unknown", "Apache-2.0 OR MIT"))
components.append(native_component("platform", platform.platform(), "NOASSERTION"))

epoch = os.environ.get("SOURCE_DATE_EPOCH")
if epoch:
    timestamp = datetime.datetime.fromtimestamp(int(epoch), datetime.timezone.utc)
else:
    timestamp = datetime.datetime.now(datetime.timezone.utc)

bom = {
    "bomFormat": "CycloneDX",
    "specVersion": "1.5",
    "version": 1,
    "metadata": {
        "timestamp": timestamp.strftime("%Y-%m-%dT%H:%M:%SZ"),
        "tools": [{"name": "native/generate-sbom.sh"}],
        "component": {
            "type": "library",
            "bom-ref": f"pkg:cargo/super-pglite-rs@{workspace_version}",
            "name": "super-pglite-rs",
            "version": workspace_version,
            "licenses": [{"license": {"name": "MIT"}}],
        },
    },
    "components": components,
}

with open(out_path, "w", encoding="utf-8") as handle:
    json.dump(bom, handle, indent=2, sort_keys=True)
    handle.write("\n")
print(f"wrote {out_path} with {len(components)} components")
PY
