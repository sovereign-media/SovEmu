#!/usr/bin/env bash
# Writes SovEmu.Backend/SovEmu.Library/core-options.csv: every option the shipped cores declare,
# per system, with its environment variable, SovEmu's default and SovEmu's notes on its cost. The
# documentation site links to a copy of it (SovEmu.Docs public/core-options.csv).
#
#   scripts/core-options.sh /opt/sovemu/cores     # in the image: docker compose run --rm sovemu …
#   scripts/core-options.sh path/to/cores          # the cores of scripts/cores.list's release
#
# Run it after moving to a new libretro release, or after changing a system's options, its GPU
# options or the notes in SovEmu.Library/examples/core_options_csv.rs: a test fails while the file
# and the systems table disagree. Needs the worker built (cargo build -p sovemu-worker).
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cores="${1:?usage: scripts/core-options.sh <cores dir>}"
backend="$root/SovEmu.Backend"
worker="${SOVEMU_WORKER:-$backend/target/debug/sovemu-worker}"
[ -x "$worker" ] || { echo "no worker at $worker: cargo build -p sovemu-worker" >&2; exit 1; }
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
"$worker" probe "$cores" > "$tmp/probe.json"
(cd "$backend" && cargo run -q -p sovemu-library --example core_options_csv -- "$tmp/probe.json") \
  > "$tmp/core-options.csv"
mv "$tmp/core-options.csv" "$backend/SovEmu.Library/core-options.csv"
echo "wrote $backend/SovEmu.Library/core-options.csv ($(($(wc -l < "$backend/SovEmu.Library/core-options.csv") - 1)) options)"
