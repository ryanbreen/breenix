#!/bin/sh
# Guest administrator only. Read a trusted chroot replay bundle from stdin.
set -eu
PATH=/sbin:/bin:/usr/sbin:/usr/bin
export PATH
test "$(uname -s)" = FreeBSD
test "$(id -u)" = 0
test "$(sysctl -n security.jail.jailed)" = 0
test "$#" = 0

# Keep the parent private even while the jail's root is mounted.
umask 077
base=$(mktemp -d /var/run/breplay.XXXXXXXX)
root=$base/root
mkdir "$root"
cleanup() {
    if test -n "${jid:-}"; then
        jail -qR "$jid"
        umount "$root/dev"
    fi
    if test -n "${mounted:-}"; then
        umount "$root"
    fi
    rmdir "$root" "$base"
}
jid=
mounted=
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
mount -t tmpfs -o nosuid,size=256m tmpfs "$root"
mounted=yes
mkdir -p "$root/dev" "$root/replay" "$root/rescue" "$root/usr/bin" \
    "$root/sbin" "$root/libexec" "$root/lib"
# FreeBSD 15.2 runtime libraries for the guarded artifacts, nice, and sysctl.
# Copy base files only. Neither the checkout nor the login home is mounted.
for file in /rescue/tar /usr/bin/nice /sbin/sysctl /libexec/ld-elf.so.1 \
    /lib/libc.so.7 /lib/libsys.so.7 /lib/libjail.so.1 /lib/libutil.so.10 \
    /lib/libthr.so.3 /lib/libgcc_s.so.1 /lib/libm.so.5; do
    install -m 0555 "$file" "$root$file"
done

# jail(8) ruleset 4 restricts devfs. Use the returned JID for both jexec
# calls. Unpack only after entering the jail, then run the fixed suite.
jid=$(jail -ic path="$root" persist ip4=disable ip6=disable mount.devfs devfs_ruleset=4)
umask 022
env -i /usr/sbin/jexec "$jid" /rescue/tar -xf - -C /replay
env -i /usr/sbin/jexec -d /replay "$jid" /usr/bin/nice -n 15 \
    ./breplay ./chroot userland/chroot/suite work
