#!/usr/bin/env bash
#
# Prints what ./versions.json pins for one artifact built in another repository. It is the only
# reader of that file: fetch-web.sh and CI ask it rather than parsing the file themselves, so a
# malformed one fails in one place, with one message.
#
#   scripts/pin.sh web            # v0.1.0, the release a server release takes
#   scripts/pin.sh web sha256     # that release's asset's SHA-256
#
# versions.json maps each artifact to a release tag in its repository and the SHA-256 of the
# asset it downloads:
#
#   web   sovereign-media/SovEmu.Web   the web client's bundle (sovemu-web-<version>.tar.gz)
#
# A bleeding build takes the web client's `bleeding` instead, whatever the pin (#308): the pin is
# what a release, and a local build, takes. Move it with scripts/pin.sh's caller in mind: the
# checksum must be the new release's (`curl -fsSL <asset> | shasum -a 256`).

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
name="${1:?usage: scripts/pin.sh <artifact> [release|sha256]}"
field="${2:-release}"

value=$(jq -er --arg name "$name" --arg field "$field" '.[$name][$field] // empty' "$root/versions.json") || {
  echo "pin.sh: versions.json pins no $field for '$name'" >&2
  exit 1
}
echo "$value"
