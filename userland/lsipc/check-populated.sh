#!/bin/sh
# Run in the Linux capture image with the path to the built lsipc.
set -eu
export LC_ALL=C
for flag in m q s; do
    case "$flag" in
        m) object=$(ipcmk -M 5000) ;;
        q) object=$(ipcmk -Q) ;;
        s) object=$(ipcmk -S 2) ;;
    esac
    id=${object##* }
    trap 'ipcrm "-$flag" "$id"' EXIT
    table=$("$1" "-$flag" -b)
    printf '%s\n' "$table" | awk -v id="$id" -v flag="$flag" '
        $1 ~ /^0x/ && $2 == id {
            if (flag == "m" && $5 == 5000 && $6 == 0) found=1
            if (flag == "s" && $5 == 2) found=1
            if (flag == "q" && $5 == 0 && $6 == 0) found=1
        }
        END {exit !found}'
    ipcrm "-$flag" "$id"
    trap - EXIT
done
