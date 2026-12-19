#!/bin/sh
# Exercise just the EXIT trap with shell functions in place of guest tools.
set -eu
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
sed -n '/^cleanup() {/,/^}/p' scripts/freebsd-chroot-jail.sh > "$tmp/cleanup"
# shellcheck disable=SC1091
. "$tmp/cleanup"
base=/test
root=$base/root
jid=37
export mounted=yes
jail() { echo "$*"; return 2; }
umount() { echo "$*"; return 3; }
rmdir() { echo "$*"; return 4; }
for status in 0 17; do
    result=0
    (trap cleanup EXIT; exit "$status") > "$tmp/log" 2> "$tmp/errors" || result=$?
    printf '%s\n' "-qR $jid" "$root/dev" "$root" "$root" "$base" > "$tmp/expected"
    diff -u "$tmp/expected" "$tmp/log"
    printf 'cleanup failed: %s\n' "jail -qR $jid" "umount $root/dev" "umount $root" \
        "rmdir $root" "rmdir $base" > "$tmp/expected"
    diff -u "$tmp/expected" "$tmp/errors"
    if test "$status" = 0; then
        test "$result" -ne 0
    else
        test "$result" = "$status"
    fi
done
