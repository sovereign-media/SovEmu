#!/usr/bin/env bash
# Copies what the image runs into a directory that becomes the root of the image `FROM scratch`
# (#272): every file of the named Debian packages and of the packages they depend on, as dpkg
# lists them, so files a library opens at run time come too (Mesa's DRI drivers, libglvnd's vendor
# files, the time zones), and nothing the image never runs (apt, dpkg, perl, a shell, coreutils).
#
#   scripts/runtime-rootfs.sh OUT PACKAGE...
#
# Runs as root in the Dockerfile's `rootfs` stage, after the packages are installed. Besides the
# packages' files it writes users and groups, the linker's cache, the CA bundle, the folders SovEmu
# uses, and dpkg's record of each package in /var/lib/dpkg/status.d, where image scanners look for
# what a distroless image holds.
set -euo pipefail

out=$1
shift

# Dependencies that only maintainer scripts and package tools use: never at run time.
skip=" debconf debconf-2.0 perl-base dpkg apt adduser passwd login bash dash coreutils
       debianutils sed grep findutils diffutils tar gzip util-linux mount base-files base-passwd
       init-system-helpers openssl sensible-utils "

installed() { [ "$(dpkg-query -W -f='${db:Status-Status}' "$1" 2>/dev/null)" = installed ]; }

# Which installed package provides each virtual name (`debconf-2.0`, `libgl1-…`).
declare -A provider
while read -r pkg provides; do
    for name in ${provides//,/ }; do
        [[ $name == \(* || $name == *\) || $name == '=' ]] && continue
        provider[${name%%:*}]=${provider[${name%%:*}]:-$pkg}
    done
done < <(dpkg-query -W -f='${db:Status-Status} ${Package} ${Provides}\n' \
    | awk '$1 == "installed" { $1 = ""; print }')

# The closure of the packages over Depends and Pre-Depends, the first installed alternative of each.
declare -A wanted
queue=("$@")
while [ ${#queue[@]} -gt 0 ]; do
    pkg=${queue[0]}
    queue=("${queue[@]:1}")
    [ -n "${wanted[$pkg]:-}" ] && continue
    installed "$pkg" || { echo "runtime-rootfs: $pkg is not installed" >&2; exit 1; }
    wanted[$pkg]=1
    depends=$(dpkg-query -W -f='${Pre-Depends}, ${Depends}' "$pkg")
    IFS=',' read -ra groups <<<"$depends"
    for group in "${groups[@]}"; do
        IFS='|' read -ra alternatives <<<"$group"
        chosen=
        for alternative in "${alternatives[@]}"; do
            name=$(sed -E 's/\(.*\)//; s/:[a-z0-9]+//; s/[[:space:]]//g' <<<"$alternative")
            [ -z "$name" ] && continue
            if installed "$name"; then chosen=$name; break; fi
            if [ -n "${provider[$name]:-}" ]; then chosen=${provider[$name]}; break; fi
        done
        [ -z "$chosen" ] && continue
        [[ $skip == *" $chosen "* ]] && continue
        queue+=("$chosen")
    done
done

mkdir -p "$out"
# The merged-/usr links (/bin → usr/bin, /lib → usr/lib, …), so a path either way resolves.
for link in /bin /sbin /lib /lib64; do
    [ -L "$link" ] && cp -a "$link" "$out$link"
done

# Every file and link the packages hold, under its real directory (never through a merged-/usr
# link, which would make a real /lib beside the link). Directories come with their parents.
for pkg in $(printf '%s\n' "${!wanted[@]}" | sort); do
    dpkg-query -L "$pkg"
done | sort -u | while IFS= read -r path; do
    [ -L "$path" ] || [ -f "$path" ] || continue
    real="$(realpath -e "$(dirname "$path")")/$(basename "$path")"
    [ -e "$out$real" ] || [ -L "$out$real" ] || cp -a --parents "$real" "$out"
done

# Written by the packages' scripts, not listed: the CA bundle and its links, the time zone.
cp -a --parents /etc/ssl/certs "$out"
[ -e /etc/localtime ] && cp -a --parents /etc/localtime "$out"
cp -a --parents /etc/os-release /usr/lib/os-release "$out"

# Who runs it, and how names resolve: files, then DNS (both built into glibc).
cat >"$out/etc/passwd" <<'EOF'
root:x:0:0:root:/root:/usr/sbin/nologin
sovemu:x:1000:1000:SovEmu:/sov-data:/usr/sbin/nologin
EOF
cat >"$out/etc/group" <<'EOF'
root:x:0:
sovemu:x:1000:
EOF
cat >"$out/etc/nsswitch.conf" <<'EOF'
passwd: files
group: files
hosts: files dns
EOF

# The linker's cache over the tree: the NVIDIA container toolkit adds its driver's libraries and
# runs ldconfig again, so ld.so.conf and ld.so.conf.d (libc-bin's) come too.
ldconfig -r "$out"

# The folders SovEmu uses: the data volume (the user's), the library mount, and /tmp.
install -d -m 0755 "$out/opt/sovemu" "$out/sov-library"
install -d -m 0755 -o 1000 -g 1000 "$out/sov-data"
install -d -m 1777 "$out/tmp"

# What the image holds, for scanners: each package's dpkg record, as distroless images keep it.
install -d "$out/var/lib/dpkg/status.d"
for pkg in "${!wanted[@]}"; do
    dpkg-query -s "$pkg" >"$out/var/lib/dpkg/status.d/$pkg"
done

echo "runtime-rootfs: $(printf '%s\n' "${!wanted[@]}" | sort | tr '\n' ' ')" >&2
du -sh "$out" >&2
