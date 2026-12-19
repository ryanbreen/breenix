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
rejected() {
    if error=$(doas -n "$script" 2>&1); then
        echo "accepted $1" >&2
        exit 1
    fi
    case "$error" in *"unverified bundle"*) ;; *) echo "$error" >&2; exit 1 ;; esac
}
printf 'bad\n' | rejected 'unsigned bundle'

# Sign the exact input in the right namespace, but with a fresh key.
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
ssh-keygen -q -t ed25519 -N '' -f "$tmp/key"
printf 'test bundle\n' > "$tmp/bundle"
ssh-keygen -q -Y sign -f "$tmp/key" -n breplay-chroot "$tmp/bundle"
base64 < "$tmp/bundle.sig" | tr -d '\n' > "$tmp/request"
printf '\n' >> "$tmp/request"
cat "$tmp/bundle" >> "$tmp/request"
head -n 1 "$tmp/request" | base64 -d > "$tmp/signature"
tail -n +2 "$tmp/request" |
    ssh-keygen -q -Y check-novalidate -n breplay-chroot -s "$tmp/signature"
rejected 'bundle signed by another key' < "$tmp/request"
echo 'Denied four other invocations, an unsigned bundle, and a bundle signed by another key.'
