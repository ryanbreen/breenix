#!/usr/bin/env bash
# One worker per row. Both commands run here, inside the image for Linux.
set -euo pipefail
export LC_ALL=C
unset GZIP BZIP2 BZIP XZ_OPT XZ_DEFAULTS GREP_OPTIONS GREP_COLOR GREP_COLORS
source_file=$1 ours=$2 ref=$3 mode=$4 order=$5
shift 5
if (( BASH_VERSINFO[0] < 5 )); then
    echo 'speedbench needs Bash 5 for EPOCHREALTIME' >&2
    exit 2
fi

# Use local files for the timed reads, including on Docker Desktop.
cp "$source_file" input
"$ours" "$@" <input >candidate
"$ref" "$@" <input >reference
case "$mode" in
    grep)
        cmp -s candidate reference || { echo 'grep output mismatch' >&2; exit 1; }
        ;;
    encode|decode)
        "$ref" -d -c <candidate >decoded
        cmp -s decoded input || { echo 'reference could not restore our stream' >&2; exit 1; }
        "$ours" -d -c <reference >ours.decoded
        cmp -s ours.decoded input || { echo 'we could not restore reference stream' >&2; exit 1; }
        if [[ $mode == decode ]]; then
            # Both decoders get the same reference stream.
            set -- -d -c
            "$ref" "$@" <reference >ref.decoded
            cmp -s ref.decoded input || { echo 'reference decode mismatch' >&2; exit 1; }
            mv reference input
            mv ours.decoded candidate
            mv ref.decoded reference
        fi
        ;;
    *) exit 2 ;;
esac
wc -c <candidate
wc -c <reference

# Warm both execution paths with the same file descriptors as the samples.
"$ours" "$@" <input >/dev/null
"$ref" "$@" <input >/dev/null
exec 3>&2
TIMEFORMAT='%3U %3S'
measure_command() {
    local start end
    start=$EPOCHREALTIME
    { time "$@" <input >/dev/null 2>&3; } 2>&1
    end=$EPOCHREALTIME
    printf '%s\n' "$(( 10#${end/./} - 10#${start/./} ))"
}
for (( i=0; i<${#order}; ++i )); do
    if [[ ${order:i:1} == O ]]; then
        measure_command "$ours" "$@"
        measure_command "$ref" "$@"
    else
        measure_command "$ref" "$@"
        measure_command "$ours" "$@"
    fi
done
