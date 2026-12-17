#!/bin/sh
# Run as root in a disposable Linux container with the path to gzip.
set -eu
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
printf 'data\n' > "$dir/a"
chmod 640 "$dir/a"
chown 65534:0 "$dir" "$dir/a"

# The caller owns the file but cannot assign its group to the new file.
convert() {
    setpriv --reuid=65534 --regid=65534 --clear-groups "$@" 2>"$dir/err"
    test ! -s "$dir/err"
}
convert "$1" "$dir/a"
test ! -e "$dir/a"
test "$(stat -c '%u:%g:%a' "$dir/a.gz")" = 65534:65534:640
chown 65534:0 "$dir/a.gz"
convert "$1" -d "$dir/a.gz"
test ! -e "$dir/a.gz"
test "$(stat -c '%u:%g:%a' "$dir/a")" = 65534:65534:640
printf 'data\n' | cmp - "$dir/a"
