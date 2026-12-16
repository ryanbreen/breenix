set -eu
path=/usr/bin/$1
if [ ! -x "$path" ]; then path=/usr/sbin/$1; fi
test -f "$path" && test -x "$path" || exit 125
owner=$(dpkg-query -S "$path")
printf '%s\t' "$path"
dpkg-query -W -f='${Package} ${Version}\n' "${owner%%:*}"
