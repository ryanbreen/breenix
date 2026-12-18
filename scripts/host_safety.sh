#!/bin/sh
# Cargo uses each package as cwd. Give tests private scratch for relative
# writes (including ../target), keeping fixture inputs and artifacts read-only.
set -eu
# Match the pinned image account even when its login directory is absent.
# Writable scratch remains under /tmp.
while IFS=: read -r name password uid gid gecos home shell; do
    if [ "$uid" = 65534 ]; then
        export HOME="$home"
        break
    fi
done < /etc/passwd
if [ "$1" = /fixture ]; then
    # Some standalone rustc fixtures write next to their own executable.
    shift
    cp /fixture /tmp/fixture
    chmod 700 /tmp/fixture
    exec /tmp/fixture "$@"
fi
case "$PWD" in
    */userland/*)
        mkdir -p /tmp/work/package /tmp/work/target
        for input in "$PWD"/*; do
            case "$input" in */target) continue ;; esac
            ln -s "$input" /tmp/work/package/
        done
        cd /tmp/work/package
        ;;
esac
exec "$@"
