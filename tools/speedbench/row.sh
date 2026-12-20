#!/usr/bin/env bash
# One isolated working directory per row. Only invoke runs under the clock.
set -euo pipefail
if (( BASH_VERSINFO[0] < 5 )); then
    echo 'speedbench needs Bash 5 for EPOCHREALTIME' >&2
    exit 2
fi
export LC_ALL=${SB_LOCALE:-C} TZ=UTC
unset GZIP BZIP2 BZIP XZ_OPT XZ_DEFAULTS GREP_OPTIONS GREP_COLOR GREP_COLORS \
    POSIXLY_CORRECT BLOCK_SIZE BLOCKSIZE DU_BLOCK_SIZE LS_BLOCK_SIZE TIME_STYLE \
    QUOTING_STYLE LS_COLORS TAR_OPTIONS GAWK_READ_TIMEOUT SORT_OPTIONS CDPATH
umask 022
cache=$1 ours=$2 ref=$3 mode=$4 order=$5
shift 5
args=("$@")
verify=${SB_VERIFY:-exact} setup=${SB_SETUP:-} expected_status=${SB_STATUS:-0}
root=$PWD
scripts=$(cd "$(dirname "$0")" && pwd)
input=/dev/null
read -ra inputs <<< "${SB_DATA:-}"
if [[ -n ${SB_LIST:-} ]]; then
    mapfile -d '' -t extra < "$cache/$SB_LIST"
    args+=("${extra[@]}")
fi

fail() { echo "$*" >&2; exit 1; }

# The original filter interface also accepts a single file.
if [[ -f $cache ]]; then
    cp "$cache" input
    input=$root/input
else
    mkdir -p work
    cd work
    if [[ $mode == filter || $mode == codec ]]; then input=$PWD/${inputs[0]}; fi
fi
if [[ $verify == roundtrip && $mode != codec || ${args[0]:-} == xf || ${args[0]:-} == xzf ]]; then
    # Preserve the group write bit on the archived fixture files.
    umask 002
fi

restore() {
    if [[ $mode == tree ]]; then
        cd "$root"
        rm -rf work
        mkdir work
        cd work
    fi
    for file in "${inputs[@]}"; do
        case "$file" in
            tree|tree.b|medium|wide) tar -xpf "$cache/$file.tar" ;;
            *) cp -p "$cache/$file" "$file" ;;
        esac
    done
    case "$setup" in
        cross) rm -rf /other/dst ;;
        copy) cp big big.copy ;;
        older) touch -t 201001010000 REF ;;
        # The scratch directory is outside the archive but inside the digest.
        mtime) touch -t 201001010000 . ;;
        destination) mkdir dst ;;
    esac
    if [[ $mode == startup ]]; then mkdir empty; fi
}

prepare() {
    case "$mode" in
        tree) restore ;;
        startup)
            case "$setup" in
                mktemp) rm -f temp.* ;;
                mv) cp tiny even ;;
            esac ;;
        filter) if [[ $setup == tee ]]; then rm -f out1 out2; fi ;;
    esac
}

invoke() {
    local tool=$1 i rc=0
    if [[ $mode == startup ]]; then
        for (( i=0; i<500; i++ )); do
            if [[ $setup == mv ]]; then
                if (( i % 2 )); then "$tool" odd even; else "$tool" even odd; fi
            else
                "$tool" "${args[@]}"
            fi
        done
    else
        "$tool" "${args[@]}" || rc=$?
        [[ $rc == "$expected_status" ]] || fail "unexpected status $rc from $tool"
    fi
}

listing() {
    if [[ $OSTYPE == darwin* ]]; then
        python3 "$scripts/native_listing.py" "$setup" "$@"
        return
    fi
    local fmt='%p\t%y\t%m\t%s\t%l'
    if [[ $setup == mtime ]]; then fmt+='\t%T@'; fi
    LC_ALL=C find "$@" -printf "$fmt\0" | LC_ALL=C sort -z
    find "$@" -type f -print0 | LC_ALL=C sort -z | xargs -0 -r sha256sum --zero
}

# Use the other implementation to unpack, then compare to the source tree.
unpack() {
    local peer=$1 stream=$2
    rm -rf "$root/unpack"
    mkdir "$root/unpack"
    (cd "$root/unpack" && "$peer" "$extract" "$stream" && listing tree) > "$root/restored"
    cmp -s "$root/original" "$root/restored" || fail 'archive roundtrip mismatch'
}

normalize() {
    local file=$1 peer=$2
    case "$verify" in
        exact)
            if [[ $setup == tee ]]; then
                cmp -s "$file" out1 || fail 'first tee file mismatch'
                cmp -s "$file" out2 || fail 'second tee file mismatch'
            elif [[ $setup == mv ]]; then
                [[ ! -e odd ]] || fail 'rename left source'
                cmp -s tiny even || fail 'rename mismatch'
            fi ;;
        sorted)
            if [[ " ${args[*]} " == *" -print0 "* ]]; then
                LC_ALL=C sort -z -o "$file" "$file"
            else
                LC_ALL=C sort -o "$file" "$file"
            fi ;;
        tree-digest)
            [[ ! -s $file ]] || fail 'unexpected stdout'
            if [[ $setup == cross ]]; then
                listing . /other/dst > "$file"
            else
                listing . > "$file"
            fi ;;
        structural)
            gawk -v kind="$setup" -v start="$before" -v end="${EPOCHREALTIME%.*}" \
                -f "$scripts/verify.awk" "$file" > "$root/structure"
            if [[ $setup == mktemp ]]; then
                while IFS= read -r name; do
                    [[ -f $name && ! -s $name ]] || fail 'missing temporary file'
                done < "$file"
            fi
            mv "$root/structure" "$file" ;;
        roundtrip)
            if [[ $mode != codec ]]; then unpack "$peer" "$file"; fi ;;
        *) fail "unknown verifier $verify" ;;
    esac
}

if [[ $mode != tree ]]; then restore; fi
if [[ $verify == roundtrip && $mode != codec ]]; then
    extract=xf
    if [[ ${args[0]} == czf ]]; then extract=xzf; fi
    listing tree > "$root/original"
fi
candidate=$root/candidate
reference=$root/reference
sample=$root/sample
capture() {
    prepare
    before=${EPOCHREALTIME%.*}
    invoke "$1" < "$input" > "$2"
    normalize "$2" "$3"
}
capture "$ours" "$candidate" "$ref"
capture "$ref" "$reference" "$ours"
if [[ $mode == codec ]]; then
    "$ref" -d -c < "$candidate" > decoded
    cmp -s decoded "$input" || fail 'reference could not restore our stream'
    "$ours" -d -c < "$reference" > ours.decoded
    cmp -s ours.decoded "$input" || fail 'we could not restore reference stream'
    if [[ ${SB_DECODE:-0} == 1 ]]; then
        args=(-d -c)
        "$ref" -d -c < "$reference" > ref.decoded
        cmp -s ref.decoded "$input" || fail 'reference decode mismatch'
        mv "$reference" "$input"
        mv ours.decoded "$candidate"
        mv ref.decoded "$reference"
    fi
elif [[ $verify != roundtrip ]]; then
    cmp -s "$candidate" "$reference" || fail "$mode output mismatch"
fi
wc -c < "$candidate"
wc -c < "$reference"
capture "$ours" "$sample" "$ref"
cmp -s "$sample" "$candidate" || fail 'warm candidate output mismatch'
capture "$ref" "$sample" "$ours"
cmp -s "$sample" "$reference" || fail 'warm reference output mismatch'

exec 3>&2
TIMEFORMAT='%3U %3S'
measure_command() {
    local expected=$1 tool=$2 peer=$3 start end
    prepare
    before=${EPOCHREALTIME%.*}
    start=$EPOCHREALTIME
    { time invoke "$tool" < "$input" > "$sample" 2>&3; } 2>&1
    end=$EPOCHREALTIME
    normalize "$sample" "$peer"
    cmp -s "$sample" "$root/$expected" || fail "timed $expected output mismatch"
    printf '%s\n' "$(( 10#${end/./} - 10#${start/./} ))"
}
for (( i=0; i<${#order}; ++i )); do
    if [[ ${order:i:1} == O ]]; then
        measure_command candidate "$ours" "$ref"
        measure_command reference "$ref" "$ours"
    else
        measure_command reference "$ref" "$ours"
        measure_command candidate "$ours" "$ref"
    fi
done
