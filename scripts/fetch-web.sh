#!/usr/bin/env bash
#
# Downloads a release of the web client (sovereign-media/SovEmu.Web) into ./.web, which the image
# copies to /opt/sovemu/web (SovEmu.Backend/Dockerfile) and a local server serves with
# `--web-dir .web`. The image does not build the web client: run this before any image build (CI
# does) and before running a server from a checkout.
#
#   scripts/fetch-web.sh              # the release versions.json pins (checked against its SHA-256)
#   scripts/fetch-web.sh bleeding     # the rolling build of SovEmu.Web's main
#   scripts/fetch-web.sh v0.2.0       # any release by its tag
#
# A bleeding build of the image (CI's merge queue, main, a manual run) takes `bleeding`; a server
# release (a `v*` tag) takes the pin, and CI refuses one that pins `bleeding`. The pin is release
# metadata: it never needs moving to try a web change, only before a server release
# (scripts/pin-web.sh moves it).
#
# Its last line is `release=<what it fetched>`: the tag, or `bleeding@<commit>` for bleeding, which
# CI passes to the image (the label and build.json). The repository is public: no token is needed,
# though GH_TOKEN, when set, is sent to GitHub's API (which names bleeding's commit).
#
# Idempotent: .web is wiped and fetched again on every run.

set -euo pipefail

for tool in curl jq tar; do
  command -v "$tool" > /dev/null || { echo "fetch-web: needs $tool" >&2; exit 1; }
done

repo="sovereign-media/SovEmu.Web"
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
dest="$root/.web"
pinned="$("$root/scripts/pin.sh" web)"
release="${1:-$pinned}"

case "$release" in
  bleeding) asset="sovemu-web-bleeding.tar.gz" ;;
  v[0-9]*) asset="sovemu-web-${release#v}.tar.gz" ;;
  *)
    echo "fetch-web: '$release' is neither \`bleeding\` nor a release tag (v1.2.3, v1.2.3-rc.1)" >&2
    exit 1
    ;;
esac
url="https://github.com/$repo/releases/download/$release/$asset"
expected=""
[ "$release" = "$pinned" ] && expected="$("$root/scripts/pin.sh" web sha256)"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# Retried because `bleeding` is deleted and created again on every merge to SovEmu.Web's main: a
# build in that gap of seconds finds no such release. A pinned tag cannot hit it.
attempt=1
until curl -fsSL --retry 2 -o "$tmp/$asset" "$url"; do
  if [ "$attempt" -ge 3 ]; then
    echo "fetch-web: could not download $url after $attempt attempts: does the release exist?" >&2
    exit 1
  fi
  echo "fetch-web: attempt $attempt failed for $release, retrying in $((attempt * 5))s" >&2
  sleep "$((attempt * 5))"
  attempt=$((attempt + 1))
done

# sha256sum on Linux (coreutils), shasum on macOS.
if command -v sha256sum > /dev/null; then
  actual="$(sha256sum "$tmp/$asset" | cut -d' ' -f1)"
else
  actual="$(shasum -a 256 "$tmp/$asset" | cut -d' ' -f1)"
fi
if [ -n "$expected" ] && [ "$actual" != "$expected" ]; then
  echo "fetch-web: $asset has SHA-256 $actual, but versions.json pins $expected for $release" >&2
  exit 1
fi

rm -rf "$dest"
mkdir -p "$dest"
# Packed with `-C dist .`: index.html is at the archive's root.
tar -xzf "$tmp/$asset" -C "$dest"
if [ ! -f "$dest/index.html" ]; then
  echo "fetch-web: $asset has no index.html: it is not the web client's bundle" >&2
  exit 1
fi

name="$release"
if [ "$release" = bleeding ]; then
  # The commit bleeding was built from, as the bundle names itself (its About page).
  auth=()
  [ -n "${GH_TOKEN:-}" ] && auth=(-H "Authorization: Bearer $GH_TOKEN")
  commit="$(curl -fsSL ${auth[@]+"${auth[@]}"} "https://api.github.com/repos/$repo/releases/tags/bleeding" \
    | jq -r '.target_commitish // empty' || true)"
  [ -n "$commit" ] && name="bleeding@$commit"
fi

echo "fetch-web: $repo $name (sha256 $actual) in $dest" >&2
echo "release=$name"
