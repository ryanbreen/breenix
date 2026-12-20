#!/usr/bin/env bash
# One fresh working directory per sample. Only the command runs under the clock.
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
read -ra inputs <<< "${SB_DATA:-}"
if [[ -n ${SB_LIST:-} ]]; then
    mapfile -d '' -t extra < "$cache/$SB_LIST"
    args+=("${extra[@]}")
fi
input=/dev/null
if [[ $mode == filter || $mode == codec ]]; then input=${inputs[0]}; fi
encoded=
if [[ $verify == roundtrip && $mode != codec || ${args[0]:-} == xf || ${args[0]:-} == xzf ]]; then
    # Preserve the group write bit on the archived fixture files.
    umask 002
fi

fail() { echo "$*" >&2; exit 1; }

# Start from the cache again, whatever the last command did to its copy.
restore() {
    local file i
    cd "$root"
    rm -rf work sample
    mkdir work
    cd work
    for file in "${inputs[@]}"; do
        case "$file" in
            tree|tree.b|medium|wide) tar -xpf "$cache/$file.tar" ;;
            *) cp -p "$cache/$file" "$file" ;;
        esac
    done
    if [[ -n $encoded ]]; then cp -p "$root/encoded" encoded; fi
    case "$setup" in
        # The last byte differs, so a comparison has to read both files.
        copy)
            cp big big.copy
            printf a >> big
            printf b >> big.copy ;;
        older) touch -t 201001010000 REF ;;
        destination|create) mkdir dst ;;
        mv)
            for (( i=0; i<500; i++ )); do echo "$i" > "from.$i"; done
            touch -t 201001010000 from.* ;;
        # A copy that preserves times has to reproduce this access time.
        archive|cross)
            rm -rf /other/dst
            find tree -type f -print0 > "$root/names"
            xargs -0 touch -a -t 201801010000 < "$root/names" ;;
    esac
    # The scratch directory is outside the archives but inside the digests.
    touch -t 201001010000 .
    if [[ -n $intact ]]; then
        state > "$root/before"
    else
        identities . > "$root/sources"
    fi
    touch "$root/began"
}

native() { python3 "$scripts/native_listing.py" "$@"; }

# The run's own file times, from the clock that stamps files.
window() {
    if [[ $OSTYPE == darwin* ]]; then
        window=("$root/began" "$root/ended")
    else
        mapfile -t window < <(find "$root/began" "$root/ended" -printf '%T@\n')
    fi
}

# Times inside the run print as "now". Any other time is compared exactly.
stamps() {
    LC_ALL=C gawk -v RS='\0' -v ORS='\0' -F '\t' -v OFS='\t' -v a="${window[0]}" -v b="${window[1]}" \
        '{ if ($NF "" >= a "" && $NF "" <= b "") $NF = "now" } 1' | LC_ALL=C sort -z
}

# Paths, types, modes, links, owners, lengths, targets, modification times, and contents.
listing() {
    if [[ $OSTYPE == darwin* ]]; then
        native tree "${window[@]}" "$@"
        return
    fi
    find "$@" -printf '%p\t%y\t%m\t%n\t%U:%G\t%s\t%l\t%T@\0' | stamps
    find "$@" -type f -print0 | LC_ALL=C sort -z | xargs -0 -r sha256sum --zero
}

# Take access times before anything reads the files.
accessed() {
    if [[ $OSTYPE == darwin* ]]; then
        native accessed "${window[@]}" "$@"
    else
        find "$@" -type f -printf '%p\t%A@\0' | stamps
    fi
}

# Inode and change time expose a rewrite that puts the old times back.
state() {
    if [[ $OSTYPE == darwin* ]]; then
        native state '' '' .
    else
        find . -printf '%p\t%i\t%m\t%s\t%T@\t%C@\0'
    fi
}

# Path, link count, and the device and inode that hold it.
identities() {
    if [[ $OSTYPE == darwin* ]]; then
        native identity '' '' "$@"
    else
        find "$@" -printf '%p\t%n\t%D:%i\0'
    fi
}

# Name the path each file had before the run, or "new". A rename keeps the
# source's inode. A copy does not, and a link shares one.
origins() {
    local record
    local -A source=()
    while IFS= read -r -d '' record; do
        source[${record##*$'\t'}]=${record%$'\t'*$'\t'*}
    done < "$root/sources"
    identities "$@" > "$root/found"
    while IFS= read -r -d '' record; do
        printf '%s\t%s\0' "${record%$'\t'*$'\t'*}" "${source[${record##*$'\t'}]-new}"
    done < "$root/found" | LC_ALL=C sort -z
}

members() { "$ref" --numeric-owner -tvf "$1" | LC_ALL=C sort; }
entries() (
    shopt -s dotglob nullglob
    window=('' '')
    listing ./*
)

# The other implementation unpacks. Compare everything it produced with the
# source tree, and the members themselves with the reference's archive.
unpack() {
    local peer=$1 stream=$2
    rm -rf "$root/unpack"
    mkdir "$root/unpack"
    (cd "$root/unpack" && "$peer" "$extract" "$stream" && entries) > "$root/restored" ||
        fail 'archive does not unpack'
    cmp -s "$root/original" "$root/restored" || fail 'archive roundtrip mismatch'
    members "$stream" > "$root/listed"
    cmp -s "$root/members" "$root/listed" || fail 'archive member mismatch'
}

# Sorting would supply a missing final delimiter.
terminated() {
    local last
    last=$(tail -c 1 "$1" | od -An -tx1 | tr -d ' ')
    [[ ! -s $1 || $last == "$2" ]] || fail 'unterminated final record'
}

children() {
    if [[ -r /proc/loadavg ]]; then read -r _ _ _ _ pid < /proc/loadavg; else pid=0; fi
}

normalize() {
    local file=$1 peer=$2 count name
    identities "$file" > "$root/closed"
    cmp -s "$root/opened" "$root/closed" || fail 'output file was replaced'
    if [[ -n $intact ]]; then
        state > "$root/after"
        cmp -s "$root/before" "$root/after" || fail 'command changed its input'
    fi
    case "$verify" in
        exact)
            if [[ $setup == tee ]]; then
                for name in out1 out2; do
                    [[ -f $name && ! -L $name ]] || fail 'tee output is not a regular file'
                    cmp -s "$file" "$name" || fail "tee $name mismatch"
                done
                # Link counts and inodes show whether each file is its own.
                listing . >> "$file"
                origins . >> "$file"
            elif [[ $setup == fork && $forks != 0 ]]; then
                # One new process per name, besides xargs itself.
                count=$(tr -cd '\0' < "$input" | wc -c)
                (( forks > count )) || fail 'missing child processes'
            fi ;;
        sorted)
            if [[ " ${args[*]} " == *" -print0 "* ]]; then
                terminated "$file" 00
                LC_ALL=C sort -z -o "$file" "$file"
            else
                terminated "$file" 0a
                LC_ALL=C sort -o "$file" "$file"
            fi ;;
        tree-digest)
            [[ ! -s $file ]] || fail 'unexpected stdout'
            case "$setup" in
                create) accessed dst ;;
                update) accessed tree ;;
                archive) accessed dst ;;
                cross) accessed /other/dst; listing /other/dst; origins /other/dst ;;
            esac > "$file"
            listing . >> "$file"
            origins . >> "$file" ;;
        # Inodes and change times belong to this copy. Ask the reference about it.
        live)
            "$ref" "${args[@]}" > "$root/expected"
            cmp -s "$file" "$root/expected" || fail "$mode output mismatch"
            wc -l < "$root/expected" > "$file" ;;
        structural)
            terminated "$file" 0a
            if [[ $setup == mktemp ]]; then
                sed 's|^|./|' "$file" | LC_ALL=C sort > "$root/names"
                find . -mindepth 1 ! -name tiny | LC_ALL=C sort > "$root/created"
                cmp -s "$root/names" "$root/created" || fail 'missing temporary file'
                find . -name 'temp.*' -type f -perm 600 -links 1 -size 0 | LC_ALL=C sort > "$root/created"
                cmp -s "$root/names" "$root/created" || fail 'temporary file is not private'
            fi
            gawk -v kind="$setup" -v start="${start%.*}" -v end="${end%.*}" -v shell="$$" \
                -f "$scripts/verify.awk" "$file" > "$root/structure" || fail "invalid $setup output"
            mv "$root/structure" "$file" ;;
        roundtrip)
            if [[ $mode != codec ]]; then unpack "$peer" "$file"; fi ;;
        *) fail "unknown verifier $verify" ;;
    esac
}

once() { "$tool" "${args[@]}" || rc=$?; }
repeated() { for (( i=0; i<500; i++ )); do "$tool" "${args[@]}" || rc=$?; done; }
renames() { for (( i=0; i<500; i++ )); do "$tool" "from.$i" "to.$i" || rc=$?; done; }
creates() { for (( i=0; i<500; i++ )); do "$tool" "${args[@]}" "made.$i" || rc=$?; done; }
case "$mode/$setup" in
    startup/mv) run=renames ;;
    startup/mkdir) run=creates ;;
    startup/*) run=repeated ;;
    *) run=once ;;
esac
# These commands write beside their input. The other checks cover the result.
intact=1
if [[ $verify == tree-digest || $setup == mktemp || $setup == tee ]]; then intact=; fi

# Redirections open and the old output is gone before the first clock read.
# Bash prints the CPU times after the second one.
TIMEFORMAT='%3U %3S'
timed() {
    start=$EPOCHREALTIME
    "$run"
    end=$EPOCHREALTIME
}
exec 3>&2
sample() {
    local output=$2 first i
    tool=$1 rc=0
    restore
    rm -f "$output"
    : > "$output"
    identities "$output" > "$root/opened"
    children
    first=$pid
    { time timed 2>&3; } < "$input" > "$output" 2> "$root/cpu"
    children
    forks=$(( pid - first ))
    touch "$root/ended"
    [[ $rc == "$expected_status" ]] || fail "unexpected status $rc from $tool"
    window
    normalize "$output" "$3"
}
baseline() {
    sample "$ours" "$root/candidate" "$ref"
    sample "$ref" "$root/reference" "$ours"
}
measure() {
    local expected=$1 cpu
    sample "$2" "$root/sample" "$3"
    cmp -s "$root/sample" "$root/$expected" || fail "timed $expected output mismatch"
    cpu=$(< "$root/cpu")
    printf '%s %s\n' "$cpu" "$(( 10#${end/./} - 10#${start/./} ))"
}

if [[ $verify == roundtrip && $mode != codec ]]; then
    extract=xf
    if [[ ${args[0]} == czf ]]; then extract=xzf; fi
    restore
    entries > "$root/original"
    "$ref" cf "$root/pristine" tree
    members "$root/pristine" > "$root/members"
fi
baseline
if [[ $mode == codec ]]; then
    "$ref" -d -c < "$root/candidate" > "$root/decoded" || fail 'reference could not read our stream'
    cmp -s "$root/decoded" "$cache/${inputs[0]}" || fail 'reference could not restore our stream'
    "$ours" -d -c < "$root/reference" > "$root/decoded" || fail 'we could not read the reference stream'
    cmp -s "$root/decoded" "$cache/${inputs[0]}" || fail 'we could not restore the reference stream'
    if [[ ${SB_DECODE:-0} == 1 ]]; then
        mv "$root/reference" "$root/encoded"
        encoded=1 input=encoded args=(-d -c)
        baseline
        cmp -s "$root/candidate" "$cache/${inputs[0]}" || fail 'decoded output mismatch'
        cmp -s "$root/reference" "$cache/${inputs[0]}" || fail 'reference decode mismatch'
    fi
elif [[ $verify != roundtrip ]]; then
    cmp -s "$root/candidate" "$root/reference" || fail "$mode output mismatch"
fi
# An empty result cannot tell a command that worked from an immediate exit.
[[ -s $root/reference || $setup == true ]] || fail 'row leaves no evidence'
wc -c < "$root/candidate"
wc -c < "$root/reference"
measure candidate "$ours" "$ref" > "$root/warm"
measure reference "$ref" "$ours" > "$root/warm"
for (( i=0; i<${#order}; ++i )); do
    if [[ ${order:i:1} == O ]]; then
        measure candidate "$ours" "$ref"
        measure reference "$ref" "$ours"
    else
        measure reference "$ref" "$ours"
        measure candidate "$ours" "$ref"
    fi
done
