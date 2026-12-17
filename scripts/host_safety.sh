#!/bin/sh
# Cargo uses each package as cwd. Give tests private scratch for relative
# writes (including ../target), keeping fixture inputs and artifacts read-only.
set -eu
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
