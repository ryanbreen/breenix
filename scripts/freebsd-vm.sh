#!/bin/sh
# Preserve stdout for binary transfers, keeping lock notices on stderr.
set -eu
# The private assignments live outside the checkout.
# shellcheck source=/dev/null
. "${FREEBSD_VM_CONFIG:-$HOME/.config/breenix/freebsd-vm}"
: "${instance:?}" "${lock:?}" "${jump:?}"
case "$instance" in *[!a-z0-9-]*|freebsd-) exit 2 ;; freebsd-*) ;; *) exit 2 ;; esac
test "$instance" != "${gate:?}"
case "$lock" in ''|*[!a-zA-Z0-9._-]*) exit 2 ;; esac
case "${1-}" in
    start|stop|ssh)
        exec "$HOME/.claude/tools/deploy-lock.sh" run "$lock" -- "$0" locked "$@" 3>&1 >&2 ;;
    locked)
        # Only the lock holder may invoke this internal entry point.
        grep -Fqx "pid=$PPID" "${DEPLOY_LOCK_DIR:-$HOME/.claude/locks}/$lock.lock/info"
        shift
        exec 1>&3 3>&- ;;
    *) echo "usage: $0 start | stop | ssh [command ...]" >&2; exit 2 ;;
esac
case "$1" in
    start)
        # Fail closed if either reviewed CPU set has changed.
        test "$(ssh "$jump" incus config get "$gate" limits.cpu --expanded)" = "${gate_pins:?}"
        test "$(ssh "$jump" incus config get "$instance" limits.cpu --expanded)" = "${pins:?}"
        exec ssh "$jump" incus start "$instance" ;;
    stop)
        exec ssh "$jump" incus stop "$instance" --timeout 90 ;;
    ssh)
        shift
        : "${identity:?}" "${guest:?}"
        exec ssh -o BatchMode=yes -o StrictHostKeyChecking=yes \
            -o UserKnownHostsFile="${known_hosts:-$HOME/.config/breenix/freebsd-known-hosts}" \
            -o PreferredAuthentications=publickey \
            -o IdentitiesOnly=yes -i "$identity" -o "ProxyCommand=ssh -S none $jump -W %h:%p" "$guest" "$@" ;;
esac
