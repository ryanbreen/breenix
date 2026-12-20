# Arguments, colors, and drawing for the demos. A demo sources this file from its own
# directory, after it sets `self` to its real path. It is not a command.
set -u
LC_ALL=C.UTF-8
export LC_ALL

check=
once=
case ${1-} in
    --check) check=1 once=1; shift ;;
    --once) once=1; shift ;;
    -h | --help)
        # The comment at the top of each demo is its help text.
        sed -n -e '1d' -e '/^#/!q' -e 's/^# \{0,1\}//p' "$self"
        exit 0 ;;
    -?*)
        echo "${self##*/}: unknown option $1. Try --help." >&2
        exit 2 ;;
esac

tab=$(printf '\t')
width=${COLUMNS:-}
if [ -z "$width" ] && [ -t 1 ]; then
    width=$(tput cols 2>/dev/null)
fi
case $width in '' | *[!0-9]*) width=80 ;; esac
if [ -n "$check" ] || [ "$width" -gt 80 ]; then width=80; fi
if [ "$width" -lt 40 ]; then width=40; fi
width=$((width - 2))

bold='' dim='' red='' green='' yellow='' cyan='' reset=''
if [ -z "$check" ] && { [ -t 1 ] || [ "${DEMO_COLOR-}" = always ]; }; then
    colors=$(tput colors 2>/dev/null)
    if [ "${colors:-0}" -ge 8 ]; then
        bold=$(tput bold) dim=$(tput dim) reset=$(tput sgr0)
        red=$(tput setaf 1) green=$(tput setaf 2) yellow=$(tput setaf 3) cyan=$(tput setaf 6)
    fi
fi

# The commands that a demo runs put their own temporary files in its scratch directory too.
# Its path is absolute, because a demo may change directory.
outer=${TMPDIR-}
work=$(mktemp -d) && work=$(CDPATH='' cd -- "$work" && pwd -P) || exit 1
TMPDIR=$work
export TMPDIR
# POSIX lets rmdir refuse a directory that a process is working in, and Breenix does.
trap 'cd / && rm -rf "$work"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# become COMMAND...: give up the scratch directory and run the command instead of this demo
become() {
    rm -rf "$work"
    if [ -n "$outer" ]; then TMPDIR=$outer; else unset TMPDIR; fi
    exec "$@"
}

# line COUNT: that many horizontal strokes
line() {
    if [ "$1" -gt 0 ]; then printf '─%.0s' $(seq "$1"); fi
}

# boxed COLOR TEXT...: the texts, one to a row, inside a box
boxed() {
    edge=$1
    shift
    inner=$((width - 4))
    printf '%s╭%s╮%s\n' "$edge" "$(line $((width - 2)))" "$reset"
    for text; do
        printf '%s│%s %-*.*s %s│%s\n' "$edge" "$reset" "$inner" "$inner" "$text" "$edge" "$reset"
    done
    printf '%s╰%s╯%s\n' "$edge" "$(line $((width - 2)))" "$reset"
}

banner() { boxed "$bold$cyan" "$@"; }

section() {
    printf '\n%s── %s %s%s\n' "$bold$cyan" "$1" "$(line $((width - ${#1} - 4)))" "$reset"
}

field() { printf '  %s%-16s%s %s\n' "$dim" "$1" "$reset" "$2"; }

pass() { printf '  %s✓%s %s\n' "$green" "$reset" "$1"; }

# A failure may come from the end of a pipeline, which is a process of its own, so the count
# is in a file.
fail() {
    echo "$1" >> "$work/failures"
    printf '  %s✗ %s%s\n' "$red" "$1" "$reset"
}

# expect TEXT COMMAND...: run the command and report whether it succeeded
expect() {
    label=$1
    shift
    if "$@"; then pass "$label"; else fail "$label"; fi
}

# drawing COMMAND...: run a command that draws the rows on standard input. The input of a
# check is fixed, so if it has no rows, a command before this one failed.
drawing() {
    cat > "$work/drawing"
    if [ -n "$check" ] && [ ! -s "$work/drawing" ]; then fail "nothing reached $1"; fi
    "$@" < "$work/drawing" || fail "$1 failed"
}

# table [COLUMN OPTION]...: align tab-separated rows and pick out the heading
table() {
    drawing column -t -s "$tab" "$@" | sed -e "1s/.*/$bold&$reset/" -e 's/^/  /'
}

# meters: rows of NAME, PERCENT, and DETAIL become bars colored by how full they are
meters() {
    drawing awk -F '\t' -v size="$((width - 44))" -v low="$green" -v mid="$yellow" -v high="$red" \
        -v dim="$dim" -v reset="$reset" '{
        filled = int($2 * size / 100 + 0.5)
        if (filled > size) filled = size
        bar = ""
        for (i = 0; i < filled; i++) bar = bar "█"
        rest = ""
        for (; i < size; i++) rest = rest "░"
        color = $2 >= 85 ? high : $2 >= 60 ? mid : low
        printf "  %-10.10s %s%s%s%s%s %3d%%  %s\n", $1, color, bar, dim, rest, reset, $2, $3
    }'
}

# chart: rows of COUNT and LABEL become bars scaled to the largest count
chart() {
    drawing awk -F '\t' -v size="$((width - 48))" -v color="$cyan" -v reset="$reset" '
        { count[NR] = $1; label[NR] = $2; if ($1 > most) most = $1 }
        END {
            for (row = 1; row <= NR; row++) {
                filled = most ? int(count[row] * size / most + 0.5) : 0
                if (count[row] && !filled) filled = 1
                bar = ""
                for (i = 0; i < filled; i++) bar = bar "█"
                printf "  %-30.30s %8d %s%s%s\n", label[row], count[row], color, bar, reset
            }
        }'
}

# counted: the output of uniq -c as COUNT, a tab, and the line
counted() { sed -E "s/^ *([0-9]+) /\\1$tab/"; }

human() { numfmt --to=iec --suffix=B "$1"; }

# serve FILE: answer one HTTP request on the loopback interface and set `url` to reach it.
# nc names its port once it listens, and reading that line is the signal to go on. Without a
# port the demo ends, because a check must not go on to fetch something else.
serve() {
    mkfifo "$work/bound" || exit 1
    exec 5<> "$work/bound"
    rm "$work/bound"
    {
        printf 'HTTP/1.1 200 OK\r\nContent-Length: %s\r\nConnection: close\r\n\r\n' \
            "$(wc -c < "$1" | tr -d ' ')"
        cat "$1"
    } | nc -l -v 127.0.0.1 0 2>&5 > /dev/null &
    read -r bound <&5
    port=${bound##*[: ]}
    case $port in
        '' | *[!0-9]*)
            echo "${self##*/}: nc did not listen: $bound" >&2
            exit 1 ;;
    esac
    url=http://127.0.0.1:$port/
}

# finish TEXT: the closing summary. The demo fails if any of its steps did. So does a check
# that does not come to `fixed`, the summary of its fixed input.
finish() {
    if [ -n "$check" ] && [ "$1" != "$fixed" ]; then fail "the summary is not: $fixed"; fi
    echo
    if [ ! -e "$work/failures" ]; then
        boxed "$bold$green" "$1"
        exit 0
    fi
    boxed "$bold$red" "$1" "Failed steps: $(wc -l < "$work/failures" | tr -d ' ')"
    exit 1
}
