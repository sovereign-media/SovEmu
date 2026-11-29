#!/usr/bin/env bash
#
# Pins the web client's release a server release takes: writes its tag and its asset's SHA-256
# into ./versions.json, which scripts/pin.sh reads and CI's release build checks (#312).
#
#   scripts/pin-web.sh v0.2.0        # a release
#   scripts/pin-web.sh v0.2.0-rc.1   # a release candidate, to try in a server release candidate
#
# Cutting a server release, in order: tag the web client (sovereign-media/SovEmu.Web), wait for its
# release, pin it here (this script, then a pull request), and tag the server on the merged
# commit (.claude/rules/container.md). `bleeding` is refused: it moves, and a release never
# ships a moving web client.

set -euo pipefail

for tool in curl jq; do
  command -v "$tool" > /dev/null || { echo "pin-web: needs $tool" >&2; exit 1; }
done

release="${1:?usage: scripts/pin-web.sh vX.Y.Z[-rc.N]}"
if [[ ! "$release" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-rc\.[0-9]+)?$ ]]; then
  echo "pin-web: '$release' is not a web client release (vX.Y.Z or vX.Y.Z-rc.N); bleeding is never pinned" >&2
  exit 1
fi

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
asset="sovemu-web-${release#v}.tar.gz"
url="https://github.com/sovereign-media/SovEmu.Web/releases/download/$release/$asset"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
curl -fsSL --retry 2 -o "$tmp/$asset" "$url" || {
  echo "pin-web: could not download $url: is $release released?" >&2
  exit 1
}
if command -v sha256sum > /dev/null; then
  sha="$(sha256sum "$tmp/$asset" | cut -d' ' -f1)"
else
  sha="$(shasum -a 256 "$tmp/$asset" | cut -d' ' -f1)"
fi

jq --arg release "$release" --arg sha "$sha" '.web = {release: $release, sha256: $sha}' \
  "$root/versions.json" > "$tmp/versions.json"
mv "$tmp/versions.json" "$root/versions.json"
echo "pin-web: versions.json pins the web client at $release (sha256 $sha)" >&2
