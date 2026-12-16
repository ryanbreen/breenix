set -eu
path=/usr/bin/$1
if [ ! -x "$path" ]; then path=/usr/sbin/$1; fi
test -f "$path" && test -x "$path" || exit 125
# Debian alternatives (vi, ex, view) are owned at their destination.
# Invoke the original path below so the program still sees its alias.
owner=$(dpkg-query -S "$path" 2>/dev/null) || owner=$(dpkg-query -S "$(readlink -f "$path")")
printf '%s\t' "$path"
dpkg-query -W -f='${Package} ${Version}\n' "${owner%%:*}"
