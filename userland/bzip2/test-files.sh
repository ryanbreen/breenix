#!/bin/sh
# Run in the pinned bcapture image with the three command binaries in /bins.
set -eu
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"

# Compare both streams and the exit code, including the remaining-file count.
data_error() {
    cmd=$1
    shift
    for dir in /usr/bin /bins; do
        rc=0
        "$dir/$cmd" "$@" <bad.bz2 >"$(basename "$dir").out" 2>"$(basename "$dir").err" || rc=$?
        test "$rc" = 2
    done
    test -f bad.bz2 && test -f good.bz2 || exit 1
    test ! -e bad && test ! -e good || exit 1
    cmp bin.out bins.out
    diff -u bin.err bins.err
}

printf 'data\n' | bzip2 -c >good.bz2
cp good.bz2 bad.bz2
# Damage only the block CRC, so small decoded bytes must stay off stdout.
printf '\000' | dd of=bad.bz2 bs=1 seek=10 conv=notrunc status=none
data_error bunzip2 bad.bz2 good.bz2
data_error bzcat bad.bz2 good.bz2
data_error bzip2 -dc
head -c 12 good.bz2 >bad.bz2
data_error bunzip2 bad.bz2 good.bz2
data_error bzip2 -dc

# A readable file can belong to another user or a group we have left.
chown 1000:1000 .
printf 'owned\n' >owned
chown 1000:0 owned
chmod 0640 owned
printf 'other\n' | bzip2 -c >other.bz2
chmod 0644 other.bz2
setpriv --reuid=1000 --regid=1000 --clear-groups /bins/bzip2 owned
setpriv --reuid=1000 --regid=1000 --clear-groups /bins/bunzip2 other.bz2
test "$(stat -c '%u:%g:%a' owned.bz2)" = 1000:1000:640
test "$(stat -c '%u:%g:%a' other)" = 1000:1000:644
test "$(bzcat owned.bz2)" = owned
test "$(cat other)" = other
test ! -e owned
test ! -e other.bz2

# Before the option terminator, a lone dash selects the stdin path.
printf 'literal\n' >./-
printf 'data\n' | /bins/bzip2 -c - >stdin.bz2
test "$(bzcat stdin.bz2)" = data
/bins/bzip2 -c -- - </dev/null >literal.bz2
test "$(bzcat literal.bz2)" = literal

# Wait for the first output directory entry, without a timed sleep.
mkdir interrupted
(
    cd interrupted
    truncate -s 40000000 big
    /bins/bzip2 -k big &
    child=$!
    while test ! -e big.bz2 && test ! -e ".bzip2-$child"; do
        kill -0 "$child" || exit 1
    done
    kill -TERM "$child"
    rc=0
    wait "$child" || rc=$?
    test "$rc" = 143
    test -f big
    test -z "$(find . -mindepth 1 ! -name big)"
)
