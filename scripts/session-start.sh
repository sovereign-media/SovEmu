#!/usr/bin/env bash
# Claude Code's SessionStart hook (.claude/settings.json): every session pushes through the
# pre-push hook, so a stale schema.graphql, a clippy lint or a failing test stops the push here
# instead of costing a 20-minute container build in CI.
#
# Everywhere: turns on .githooks (git config core.hooksPath), as a developer does once per clone.
# In a cloud session (CLAUDE_CODE_REMOTE=true), a fresh machine each time, it also installs what
# the hook's cargo build needs: the system libraries CI's lint job installs, and cargo-nextest at
# the Dockerfile's pinned version. Best effort: a step that fails is reported, never fatal.
set -uo pipefail

root=$(git -C "${CLAUDE_PROJECT_DIR:-.}" rev-parse --show-toplevel 2>/dev/null) || exit 0
git -C "$root" config core.hooksPath .githooks

[ "${CLAUDE_CODE_REMOTE:-}" = "true" ] || exit 0
export PATH="$HOME/.cargo/bin:$PATH"

# SovEmu.Media links libvpx and libopus through pkg-config; bindgen needs libclang.
if ! pkg-config --exists vpx opus 2>/dev/null || ! command -v clang >/dev/null; then
  sudo=""
  [ "$(id -u)" -eq 0 ] || sudo="sudo"
  if ! { $sudo apt-get update -qq &&
    $sudo env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
      build-essential clang libclang-dev libvpx-dev libopus-dev pkg-config; } >/dev/null 2>&1; then
    echo "session-start: could not install libvpx, libopus and clang; the pre-push hook's build will fail"
  fi
fi

# cargo-nextest, the version and checksum the container's test stage pins.
if command -v cargo >/dev/null && ! cargo nextest --version >/dev/null 2>&1; then
  dockerfile="$root/SovEmu.Backend/Dockerfile"
  version=$(sed -n 's/^ARG NEXTEST_VERSION=//p' "$dockerfile")
  sha=$(sed -n 's/^ARG NEXTEST_SHA256=//p' "$dockerfile")
  tmp=$(mktemp)
  if curl -sSfL --retry 3 -o "$tmp" \
    "https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-${version}/cargo-nextest-${version}-x86_64-unknown-linux-gnu.tar.gz" &&
    echo "${sha}  ${tmp}" | sha256sum -c - >/dev/null &&
    mkdir -p "$HOME/.cargo/bin" && tar xzf "$tmp" -C "$HOME/.cargo/bin"; then
    :
  else
    echo "session-start: could not install cargo-nextest; the pre-push hook falls back to cargo test"
  fi
  rm -f "$tmp"
fi
exit 0
