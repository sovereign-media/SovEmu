#!/usr/bin/env bash
# The runs behind encode-threads-2026-11.md, from SovEmu.Backend/. Captures first:
#   scripts/encode-quality-captures.sh test-results/encode-quality/captures \
#     nes-nova snes-castle gbc-ucity megadrive-240p-scroll psx-240p-scroll
set -euo pipefail
OUT=../test-results/encode-threads
bench() {
  cargo run --release -p sovemu-media --example encode_quality -- bench \
    --captures ../test-results/encode-quality/captures --out "$OUT" --codecs vp8 \
    --kbps 1500,2500,5000 --threads 1,2,4 --timing-runs 1 --floors no "$@"
}
# The systems that encode at 2x by default (SovEmu.Library's default_prescale), then the PS1 at 1x.
bench --clips gbc-ucity,nes-nova,snes-castle,megadrive-240p-scroll --prescale 2
bench --clips psx-240p-scroll --prescale 1
