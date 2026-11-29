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

echo "=== Checking zero crates.io dependencies in Cargo.lock ==="
if grep -Eq '^source = ' "$ROOT/Cargo.lock"; then
    echo "ERROR: Cargo.lock contains external registry or git dependencies!" >&2
    grep -n -B2 -E '^source = ' "$ROOT/Cargo.lock" >&2
    exit 1
fi
echo "OK: Zero crates.io dependencies in Cargo.lock."

echo "=== Checking Sam Leffler / SGI copyright headers on all source files ==="
python3 - "$ROOT" <<'PY'
import pathlib, sys

root = pathlib.Path(sys.argv[1])
targets = []
for p in sorted((root / "crates").rglob("*.rs")):
    targets.append(p)
for p in sorted((root / "c_shim").glob("*")):
    if p.suffix in (".c", ".cpp", ".h"):
        targets.append(p)

required = [
    "Copyright (c) 1988-1997 Sam Leffler",
    "Copyright (c) 1991-1997 Silicon Graphics, Inc.",
    "Permission to use, copy, modify, distribute, and sell this software",
    "THE SOFTWARE IS PROVIDED \"AS-IS\" AND WITHOUT WARRANTY OF ANY KIND",
    "IN NO EVENT SHALL SAM LEFFLER OR SILICON GRAPHICS BE LIABLE",
]

failed = False
for p in targets:
    text = p.read_text(encoding="utf-8")
    for req in required:
        if req not in text:
            print(f"ERROR: Missing full 3-paragraph license header in {p.relative_to(root)} (missing: {req})", file=sys.stderr)
            failed = True
            break

if failed:
    sys.exit(1)
print(f"OK: Verified license headers across {len(targets)} source files.")
PY

echo "PASS: Hygiene checks passed."
