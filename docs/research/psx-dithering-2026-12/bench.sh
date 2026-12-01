#!/usr/bin/env bash
# Renders the test scene three ways (scene.py: dithered 16-bit, banded 16-bit, smooth 32-bit) and
# encodes each through the encode-quality bench, as psx-dithering-2026-12.md reports.
#
#   docs/research/psx-dithering-2026-12/bench.sh [OUT]   # OUT defaults to test-results/psx-dithering
#
# Needs Python 3 with numpy and Pillow. Never commit the frames.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../../.." && pwd)"
out="${1:-$root/test-results/psx-dithering}"
mkdir -p "$out"
python3 -I "$here/scene.py" "$out/captures"
cd "$root/SovEmu.Backend"
cargo run -q --release -p sovemu-media --example encode_quality -- bench \
  --captures "$out/captures" --out "$out/bench" \
  --clips psx-synth-dither,psx-synth-banded,psx-synth-smooth \
  --codecs vp9,vp8 --kbps 1000,2500,5000 --csv "$out/results.csv"
echo "wrote $out/results.csv"
