#!/usr/bin/env bash
# How long the backend takes to compile, measured the same way before and after a change to the
# workspace's shape (#373), so the numbers compare. Prints one line per measurement (median
# of the runs) and writes them to bench-build/<label>.tsv (gitignored).
#
#   scripts/bench-build.sh <label>              # e.g. before, after
#   RUNS=3 scripts/bench-build.sh after
#
# Each measurement starts from a warm dependency cache: only SovEmu's own crates compile.
#
#   release-server    The image's compile of sovemu-server (Dockerfile `build`): release, every
#                     SovEmu crate from scratch, no incremental, no debug info.
#   release-both      The same for sovemu-server and sovemu-worker together, as the image builds.
#   dev-<role>        `cargo build -p sovemu-server` (debug, incremental) after an edit to one file.
#   test-<role>       `cargo test --workspace --no-run` after the same edit: the test binaries.
#   clippy-<role>     `cargo clippy -p sovemu-server --all-targets` after the same edit.
#
# An edit is one comment line added at the top of a file (so every span in it moves), undone
# afterwards. The files, by role, are given by the BENCH_* variables below; their defaults are
# the files that play each role in the current layout:
#
#   resolver   a GraphQL resolver:                 BENCH_RESOLVER
#   logic      an area's logic and queries:        BENCH_LOGIC
#   wiring     the server binary's startup:        BENCH_WIRING
set -euo pipefail

label=${1:?usage: scripts/bench-build.sh <label>}
runs=${RUNS:-2}
root="$(cd "$(dirname "$0")/.." && pwd)"
backend="$root/SovEmu.Backend"
out="$root/bench-build"
mkdir -p "$out"
cd "$backend"

pick() { # <candidates...>: the first file that exists
  for f in "$@"; do [ -f "$f" ] && { echo "$f"; return; }; done
  echo "none of: $*" >&2
  exit 1
}
resolver=${BENCH_RESOLVER:-$(pick SovEmu.Api/src/library.rs SovEmu.Server/src/graphql/library.rs)}
logic=${BENCH_LOGIC:-$(pick SovEmu.Catalog/src/collections.rs SovEmu.Server/src/collections.rs)}
wiring=${BENCH_WIRING:-$(pick SovEmu.Server/src/main.rs)}

locals=$(cargo metadata --no-deps --format-version 1 |
  grep -oE '"name":"sovemu-[a-z-]+"' | sed 's/"name":"//;s/"//' | sort -u)
seconds() { # <command...>: wall time in seconds of the command, its output discarded
  local start end
  start=$(date +%s.%N)
  "$@" >/dev/null 2>&1 || { echo "failed: $*" >&2; "$@"; exit 1; }
  end=$(date +%s.%N)
  echo "$end - $start" | bc
}
median() { sort -g | awk '{a[NR]=$1} END {m=(NR%2)?a[(NR+1)/2]:(a[NR/2]+a[NR/2+1])/2; printf "%.1f", m}'; }
record() { # <name> <times...>
  local name=$1
  shift
  local m
  m=$(printf '%s\n' "$@" | median)
  printf '%-18s %7s s   (runs: %s)\n' "$name" "$m" "$*"
  printf '%s\t%s\t%s\n' "$name" "$m" "$*" >>"$out/$label.tsv"
}
edit() { # <file>: adds a comment line at the top
  sed -i "1i // bench-build $(date +%s%N)" "$1"
}
undo() { sed -i '1{/^\/\/ bench-build /d}' "$1"; }
trap 'undo "$resolver"; undo "$logic"; undo "$wiring"' EXIT

: >"$out/$label.tsv"
echo "bench-build $label: $(git -C "$root" rev-parse --short HEAD), $(nproc) cores, $(rustc --version)"
echo "  resolver=$resolver logic=$logic wiring=$wiring"

# Release, as the image compiles it.
export CARGO_TERM_COLOR=never
release() {
  CARGO_INCREMENTAL=0 CARGO_PROFILE_RELEASE_DEBUG=0 cargo build --release --locked "$@"
}
clean_release() { for p in $locals; do cargo clean -q --release -p "$p" 2>/dev/null || true; done; }
release -p sovemu-server -p sovemu-worker >/dev/null 2>&1
release -p sovemu-server >/dev/null 2>&1
for target in server both; do
  args=(-p sovemu-server)
  [ "$target" = both ] && args+=(-p sovemu-worker)
  times=()
  for _ in $(seq "$runs"); do
    clean_release
    times+=("$(seconds release "${args[@]}")")
  done
  record "release-$target" "${times[@]}"
done

# Debug, as a developer compiles it: warm first, then one edit per run.
cargo build --locked -p sovemu-server >/dev/null 2>&1
cargo test --locked --workspace --no-run >/dev/null 2>&1
cargo clippy --locked -p sovemu-server --all-targets >/dev/null 2>&1
for role in resolver logic wiring; do
  file=${!role}
  for step in dev test clippy; do
    times=()
    for _ in $(seq "$runs"); do
      edit "$file"
      case $step in
        dev) times+=("$(seconds cargo build --locked -p sovemu-server)") ;;
        test) times+=("$(seconds cargo test --locked --workspace --no-run)") ;;
        clippy) times+=("$(seconds cargo clippy --locked -p sovemu-server --all-targets)") ;;
      esac
      undo "$file"
    done
    record "$step-$role" "${times[@]}"
  done
done
