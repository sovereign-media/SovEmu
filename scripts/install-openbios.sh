#!/usr/bin/env bash
# Builds OpenBIOS, a free (MIT) replacement for the PlayStation's BIOS, from the source and commit
# the `openbios` line of scripts/cores.list pins, and lays it out as it sits in the cores' shared
# system folder (/opt/sovemu/cores/system):
#
#   openbios/openbios.bin, openbios/LICENSE
#   scph5500.bin, scph5501.bin, scph5502.bin -> openbios/openbios.bin
#
# Beetle PSX reads the BIOS of each disc's region under those names, so every region it has no
# dump for boots OpenBIOS; a dump in the BIOS folder is linked over the same name and wins
# (SovEmu.Worker/src/sysdir.rs).
#
#   scripts/install-openbios.sh --out /out/system
#
# Used by the container build (Debian). Needs bash, git, make and Debian's MIPS cross compilers
# (gcc-mipsel-linux-gnu, g++-mipsel-linux-gnu).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
out=""
while [ $# -gt 0 ]; do
  case "$1" in
    --out) out="$2"; shift 2 ;;
    -h|--help) sed -n '2,16p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
[ -n "$out" ] || { echo "--out is required" >&2; exit 2; }

read -r repo commit < <(awk '$1 == "openbios" { print $2, $3 }' "$here/cores.list")
[ -n "${commit:-}" ] || { echo "cores.list: no openbios line" >&2; exit 1; }

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
echo "==> OpenBIOS @ ${commit:0:12} from $repo"
git init --quiet "$tmp/src"
git -C "$tmp/src" fetch --quiet --depth 1 --filter=blob:none "$repo" "$commit"
git -C "$tmp/src" checkout --quiet FETCH_HEAD
# The project builds with a bare-metal mipsel-none-elf toolchain; Debian's is mipsel-linux-gnu,
# whose binutils call the same object format elf32-tradlittlemips.
make -C "$tmp/src/openbios" -j"$(nproc)" PREFIX=mipsel-linux-gnu FORMAT=elf32-tradlittlemips \
  > "$tmp/build.log" 2>&1 || { tail -n 40 "$tmp/build.log" >&2; exit 1; }
bin="$tmp/src/openbios/openbios.bin"
[ "$(stat -c %s "$bin")" = 524288 ] || { echo "openbios.bin is not 512 KiB" >&2; exit 1; }

mkdir -p "$out/openbios"
cp "$bin" "$out/openbios/openbios.bin"
cp "$tmp/src/LICENSE" "$out/openbios/LICENSE"
for name in scph5500.bin scph5501.bin scph5502.bin; do
  ln -sfn openbios/openbios.bin "$out/$name"
done
echo "    -> $out/openbios/openbios.bin, and as scph5500.bin, scph5501.bin, scph5502.bin"
