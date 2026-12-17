#!/bin/sh
# Run as an unprivileged user with the path to a Linux build of uudecode.
set -eu
case "$1" in
    /*) decoder=$1 ;;
    *) decoder=$PWD/$1 ;;
esac
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
cd "$dir"
printf 'begin-base64 644 link/out\nYWJj\n====\n' > mail
printf abc > expected
mkdir real
ln -s real link
"$decoder" -o /dev/null mail
"$decoder" -o /dev/stderr mail 2> actual
cmp expected actual
"$decoder" -o link/out mail
cmp expected real/out

# Exercise the parent walk and the saved working directory independently.
mkdir -p xo/w
trap 'chmod 700 "$dir/xo" && rm -rf "$dir"' EXIT
chmod 111 xo
test ! -r xo
"$decoder" -o "$dir/xo/w/out" mail
cmp expected xo/w/out
sed 's|link/out|xo/w/embedded|' mail | "$decoder"
cmp expected xo/w/embedded
sed 's|link/out|w/relative|' mail > relative
(cd xo && "$decoder" < ../relative)
cmp expected xo/w/relative
