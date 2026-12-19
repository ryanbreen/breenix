#!/bin/sh
# Installed by nuageinit. Accept only signed chroot replay bundles.
set -eu
PATH=/sbin:/bin:/usr/sbin:/usr/bin
export PATH
test "$(uname -s)" = FreeBSD
test "$(id -u)" = 0
test "$(sysctl -n security.jail.jailed)" = 0
test "$#" = 0
cd /

# Keep the parent private even while the jail's root is mounted.
umask 077
base=$(mktemp -d /var/run/breplay.XXXXXXXX)
root=$base/root
cleanup() {
    status=$?
    trap - EXIT
    trap '' HUP INT QUIT TERM PIPE
    attempt() {
        "$@" || {
            # A disconnected client must not interrupt the remaining steps.
            echo "cleanup failed: $*" >&2 || :
            if test "$status" = 0; then status=1; fi
        }
    }
    if test -n "${jid:-}"; then
        attempt jail -qR "$jid"
        attempt umount "$root/dev"
    fi
    if test -n "${mounted:-}"; then
        attempt umount "$root"
    fi
    attempt rmdir "$root"
    attempt rmdir "$base"
    exit "$status"
}
jid=
mounted=
trap cleanup EXIT
trap 'exit 1' HUP INT QUIT TERM PIPE
mkdir "$root"
mount -t tmpfs -o nosuid,size=256m tmpfs "$root"
mounted=yes
# The caller controls stdin. Keep a private, bounded copy, and authenticate
# the exact bytes before either extracting files or executing the runner.
head -c 67108864 > "$root/input"
head -c 1024 "$root/input" | head -n 1 > "$root/header"
tail -n +2 "$root/input" > "$root/bundle"
if ! base64 -d < "$root/header" > "$root/signature" ||
    ! ssh-keygen -q -Y verify -I breplay -n breplay-chroot \
        -f /usr/local/etc/breplay.signers -s "$root/signature" < "$root/bundle"; then
    echo "unverified bundle" >&2
    exit 1
fi
rm "$root/input" "$root/header" "$root/signature"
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
env -i /usr/sbin/jexec "$jid" /rescue/tar -xf - -C /replay < "$root/bundle"
# The caller passes no arguments, so the signed bundle selects the form.
# One that holds bu replays chroot and its helpers as links to bu.
set -- ./chroot
if test -f "$root/replay/bu"; then
    set -- --package bu ./bu
fi
env -i /usr/sbin/jexec -d /replay "$jid" /usr/bin/nice -n 15 \
    ./breplay "$@" userland/chroot/suite work < /dev/null
