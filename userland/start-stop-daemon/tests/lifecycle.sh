#!/bin/sh
# Linux, with the built start-stop-daemon as the first argument.
set -eu
tool=$1
dir=$(mktemp -d)
file=$dir/service.pid
trap 'rm -rf "$dir"' EXIT
"$tool" -S -b -m -p "$file" -x /bin/sleep -- 15 9>"$dir/lock"
pid=$(cat "$file")
test "$pid" -gt 1
test "/proc/$pid/exe" -ef /bin/sleep
test "$(ps -o sid= -p "$pid" | tr -d ' ')" = "$pid"
"$tool" -K -t -p "$file" -x /bin/sleep -n sleep -u "$(id -u)" | grep -Fx "Would send signal 15 to $pid"
leak=0
test ! -L "/proc/$pid/fd/9" || leak=1
"$tool" -K -p "$file" -x /bin/sleep --remove-pidfile
test ! -e "$file"
for i in $(seq 100); do
    if ! test -e "/proc/$pid/exe"; then
        test "$leak" = 0 || { echo "descriptor 9 leaked" >&2; exit 1; }
        exit 0
    fi
    sleep 0.01
done
exit 1
