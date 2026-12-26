#!/usr/bin/env bash
# Convert synthetic books with BINARY and validate the results.
# Usage: tests/run.sh BINARY [OUTDIR]
set -euo pipefail
binary=$1
out=${2:-test-out}
tests=$(dirname "$0")
python3 "$tests/make_mobi.py" "$out/mobi6"
python3 "$tests/make_azw3.py" "$out/kf8"
"$binary" --force "$out"/mobi6/*.{azw,mobi} "$out"/kf8/*.{azw,azw3}
for f in "$out"/mobi6/*.{azw,mobi}; do python3 "$tests/check_epub.py" "$f" "${f%.*}.epub"; done
for f in "$out"/kf8/*.epub; do python3 "$tests/check_azw3.py" "$f"; done
