#!/bin/sh
# Exercise the form selection and the EXIT trap with shell functions in place
# of guest tools.
set -eu
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# The bundle's contents select the binary that the jail replays.
sed -n '/^env -i .*\/rescue\/tar/,$p' scripts/freebsd-chroot-jail.sh > "$tmp/replay-steps"
mkdir -p "$tmp/jail/replay"
: > "$tmp/jail/bundle"
: > "$tmp/jail/replay/chroot"
replayed() (
    # shellcheck disable=SC2034
    root=$tmp/jail jid=37
    # shellcheck disable=SC2329
    env() { echo "$*"; }
    # shellcheck disable=SC1091
    . "$tmp/replay-steps"
)
replayed | grep -qF './breplay ./chroot userland/chroot/suite work'
: > "$tmp/jail/replay/bu"
replayed | grep -qF './breplay --package bu ./bu userland/chroot/suite work'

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

# Wait for the last reader to close before writing the rejection diagnostic.
mkfifo "$tmp/pipe"
true < "$tmp/pipe" &
reader=$!
exec 3>"$tmp/pipe"
wait "$reader"
sed -n '/^trap cleanup EXIT/,/^trap .*HUP/p' scripts/freebsd-chroot-jail.sh > "$tmp/setup"
set +e
(
    set -e
    jid=
    # shellcheck disable=SC1091
    . "$tmp/setup"
    echo "unverified bundle" >&2
    exit 1
) > "$tmp/log" 2>&3
result=$?
set -e
exec 3>&-
printf '%s\n' "$root" "$root" "$base" > "$tmp/expected"
diff -u "$tmp/expected" "$tmp/log"
test "$result" = 1

# Use a fresh shell so $$ targets the jail script. A second QUIT during
# unmount must not prevent either directory removal.
result=0
sh -eu -c '
    ulimit -c 0
    base=/test
    root=$base/root
    jid=
    umount() { echo "$*"; kill -s QUIT "$$"; }
    rmdir() { echo "$*"; }
    . "$1/cleanup"
    . "$1/setup"
    kill -s QUIT "$$"
    exit 2
' sh "$tmp" > "$tmp/log" || result=$?
diff -u "$tmp/expected" "$tmp/log"
test "$result" = 1
