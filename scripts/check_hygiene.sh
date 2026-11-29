#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

echo "=== Checking LICENSE ==="
for phrase in \
    "Sam Leffler" \
    "Silicon Graphics, Inc." \
    "WITHOUT WARRANTY OF ANY KIND" \
    "IN NO EVENT SHALL SAM LEFFLER OR SILICON GRAPHICS BE LIABLE"
do
    grep -q "$phrase" "$ROOT/LICENSE" || {
        echo "ERROR: LICENSE missing expected clause: $phrase" >&2
        exit 1
    }
done

echo "=== Checking zero external dependencies in Cargo.lock and Cargo.toml ==="
if grep -Eq '^source = ' "$ROOT/Cargo.lock"; then
    echo "ERROR: Cargo.lock contains external registry or git dependencies!" >&2
    grep -n -B2 -E '^source = ' "$ROOT/Cargo.lock" >&2
    exit 1
fi

python3 - "$ROOT" <<'PY'
import pathlib, sys, tomllib

root = pathlib.Path(sys.argv[1]).resolve()
cargo_files = sorted(
    p for p in root.rglob("Cargo.toml")
    if ".worktrees" not in p.relative_to(root).parts
    and "target" not in p.relative_to(root).parts
    and "dist" not in p.relative_to(root).parts
)
if not cargo_files:
    print("ERROR: No Cargo.toml files found.", file=sys.stderr)
    sys.exit(1)

forbidden_keys = {"version", "git", "branch", "tag", "rev", "registry"}
failed = False

def check_dep_table(toml_path, section_name, table):
    global failed
    if not isinstance(table, dict):
        return
    for dep_name, spec in table.items():
        if not isinstance(spec, dict) or "path" not in spec:
            print(f"ERROR: Non-path dependency '{dep_name}' in {toml_path.relative_to(root)} [{section_name}]: {spec!r}", file=sys.stderr)
            failed = True
            continue
        bad_keys = sorted(forbidden_keys & set(spec.keys()))
        if bad_keys:
            print(f"ERROR: External source keys {bad_keys} on '{dep_name}' in {toml_path.relative_to(root)} [{section_name}]", file=sys.stderr)
            failed = True
        dep_path = (toml_path.parent / spec["path"]).resolve()
        if not dep_path.is_dir() or not dep_path.is_relative_to(root):
            print(f"ERROR: Dependency path {spec['path']!r} for '{dep_name}' in {toml_path.relative_to(root)} resolves outside workspace", file=sys.stderr)
            failed = True

for toml_path in cargo_files:
    data = tomllib.loads(toml_path.read_text(encoding="utf-8"))
    for sec in ("dependencies", "dev-dependencies", "build-dependencies"):
        if sec in data:
            check_dep_table(toml_path, sec, data[sec])
    ws_deps = data.get("workspace", {}).get("dependencies")
    if ws_deps is not None:
        check_dep_table(toml_path, "workspace.dependencies", ws_deps)
    for target_cfg, target_tbl in data.get("target", {}).items():
        if isinstance(target_tbl, dict):
            for sec in ("dependencies", "dev-dependencies", "build-dependencies"):
                if sec in target_tbl:
                    check_dep_table(toml_path, f"target.{target_cfg}.{sec}", target_tbl[sec])

if failed:
    sys.exit(1)
print(f"OK: Zero external dependencies across Cargo.lock and {len(cargo_files)} Cargo.toml files.")
PY

echo "=== Checking unsafe_code lint attributes across crates ==="
python3 - "$ROOT" <<'PY'
import pathlib, re, sys

root = pathlib.Path(sys.argv[1])
expected_attrs = {
    "crates/tiff-core/src/lib.rs": "#![forbid(unsafe_code)]",
    "crates/tiff-io/src/lib.rs": "#![forbid(unsafe_code)]",
    "crates/tiff-rgba/src/lib.rs": "#![forbid(unsafe_code)]",
    "crates/tiff-rust/src/lib.rs": "#![forbid(unsafe_code)]",
    "crates/tiff-codecs/src/lib.rs": "#![deny(unsafe_code)]",
}

def strip_leading_comments_and_ws(text):
    i, n = 0, len(text)
    while i < n:
        if text[i].isspace():
            i += 1
        elif text.startswith("//", i):
            nl = text.find("\n", i)
            i = n if nl == -1 else nl + 1
        elif text.startswith("/*", i):
            depth = 1
            i += 2
            while i < n and depth > 0:
                if text.startswith("/*", i):
                    depth += 1
                    i += 2
                elif text.startswith("*/", i):
                    depth -= 1
                    i += 2
                else:
                    i += 1
        else:
            break
    return text[i:]

failed = False
for rel, expected in expected_attrs.items():
    p = root / rel
    if not p.is_file():
        print(f"ERROR: Missing crate entry file {rel}", file=sys.stderr)
        failed = True
        continue
    rest = strip_leading_comments_and_ws(p.read_text(encoding="utf-8"))
    normalized = re.sub(r"\s+", "", rest[: len(expected) + 16])
    if not normalized.startswith(expected):
        print(f"ERROR: {rel} must begin (after header/doc comments) with {expected}", file=sys.stderr)
        failed = True

if failed:
    sys.exit(1)
print(f"OK: Verified #![forbid/deny(unsafe_code)] attributes across {len(expected_attrs)} crates.")
PY

echo "=== Checking Sam Leffler / SGI copyright headers on all source files ==="
python3 - "$ROOT" <<'PY'
import pathlib, sys

root = pathlib.Path(sys.argv[1])
exts = {".c", ".cpp", ".h", ".hxx", ".hpp", ".rs"}
exempt_include = {"tiffconf.h", "tiffvers.h"}

targets = []
for p in sorted((root / "crates").rglob("*.rs")):
    targets.append(p)
for sub in ("c_shim", "tests"):
    sub_dir = root / sub
    if sub_dir.is_dir():
        for p in sorted(sub_dir.rglob("*")):
            if p.is_file() and p.suffix in exts:
                targets.append(p)
for p in sorted((root / "include").rglob("*")):
    if p.is_file() and p.suffix in exts and p.name not in exempt_include:
        targets.append(p)

for required_inc in ("include/tiff.h", "include/tiffio.h", "include/tiffio.hxx"):
    inc_path = root / required_inc
    if inc_path not in targets:
        print(f"ERROR: Missing required header {required_inc}", file=sys.stderr)
        sys.exit(1)

license_norm = " ".join((root / "LICENSE").read_text(encoding="utf-8").split())

failed = False
for p in targets:
    header_lines = []
    for line in p.read_text(encoding="utf-8").splitlines()[:40]:
        stripped = line.lstrip()
        if stripped.startswith(("/*", "*/", "*", "//")):
            stripped = stripped.lstrip("/*").rstrip("*/").strip()
        if stripped:
            header_lines.append(stripped)
    header_norm = " ".join(" ".join(header_lines).split())
    if license_norm not in header_norm:
        print(f"ERROR: Missing exact full 3-paragraph license header in {p.relative_to(root)}", file=sys.stderr)
        failed = True

if failed:
    sys.exit(1)
print(f"OK: Verified license headers across {len(targets)} source/header files (exempted generated include/tiffconf.h, include/tiffvers.h).")
PY

echo "PASS: Hygiene checks passed."
