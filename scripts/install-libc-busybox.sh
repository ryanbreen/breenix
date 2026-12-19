#!/bin/sh
# Shared native/Docker image installation of the BusyBox test corpus: the libc suite runs
# its applets from their own directory, and no directory of PATH holds them.
# Validate required names against the compiled applet list.
set -eu
check_only=0
if [ "${1:-}" = --check ]; then check_only=1; shift; fi
binaries=$1
required=$2
[ -s "$binaries/libc-busybox.elf" ] || { echo "Missing libc BusyBox ELF" >&2; exit 1; }
[ -s "$binaries/libc-busybox.links" ] || { echo "Missing libc BusyBox applet list" >&2; exit 1; }
missing=0
while IFS= read -r name; do
    [ -n "$name" ] || continue
    grep -Fqx "$name" "$binaries/libc-busybox.links" || {
        echo "Required BusyBox applet not built: $name" >&2; missing=1;
    }
done < "$required"
[ "$missing" = 0 ] || exit 1
# Reject collisions before any image file is written. userland-image.py gives a
# command with an applet's name the userland- prefix; another ELF has no such name.
for elf in "$binaries"/*.elf; do
    [ -f "$elf" ] || continue
    name=${elf##*/}; name=${name%.elf}
    [ "$name" = libc-busybox ] && continue
    if [ "$name" = busybox ] || grep -Fqx "$name" "$binaries/libc-busybox.links"; then
        echo "ELF collides with BusyBox applet: $name" >&2
        exit 1
    fi
done
[ "$check_only" = 0 ] || exit 0
image=$3
corpus=$image/usr/local/libc/bin
mkdir -p "$corpus"
cp "$binaries/libc-busybox.elf" "$corpus/busybox"
chmod 755 "$corpus/busybox"
while IFS= read -r name; do
    [ -n "$name" ] || continue
    case "$name" in */*|.|..) echo "Invalid applet name: $name" >&2; exit 1 ;; esac
    ln "$corpus/busybox" "$corpus/$name"
done < "$binaries/libc-busybox.links"
echo "  Installed libc BusyBox test corpus in /usr/local/libc/bin"
