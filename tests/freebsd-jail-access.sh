#!/bin/sh
# Run as the replay account on the provisioned guest.
set -eu
test "$(uname -s)" = FreeBSD
test "$(id -u)" != 0
script=/usr/local/sbin/freebsd-chroot-jail
conf=/usr/local/etc/doas.conf
test "$(stat -f '%u:%Lp' "$script")" = 0:555
test "$(stat -f '%u:%Lp' "$conf")" = 0:644
test "$(cat "$conf")" = "permit nopass $(id -un) as root cmd $script args"

denied() {
    if error=$(doas -n "$@" </dev/null 2>&1); then
        echo "unexpected permission for $*" >&2
        exit 1
    fi
    case "$error" in *"Operation not permitted"*) ;; *) echo "$error" >&2; exit 1 ;; esac
}
denied /usr/bin/id
denied /bin/sh
denied "$script" extra
denied /bin/sh "$script"
# A policy denial here would hide a broken installation.
if error=$(printf 'bad\n' | doas -n "$script" 2>&1); then
    exit 1
fi
case "$error" in *"unverified bundle"*) ;; *) echo "$error" >&2; exit 1 ;; esac
echo 'Denied four other invocations and an unsigned bundle.'
