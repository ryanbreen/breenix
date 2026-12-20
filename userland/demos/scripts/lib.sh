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
failures=0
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

fail() {
    failures=$((failures + 1))
    printf '  %s✗ %s%s\n' "$red" "$1" "$reset"
}

# expect TEXT COMMAND...: run the command and report whether it succeeded
expect() {
    label=$1
    shift
    if "$@"; then pass "$label"; else fail "$label"; fi
}

# step COMMAND...: one stage of a chain that checks each of its commands, which a pipeline
# cannot do. The command reads the output of the stage before it from $work/stage and puts
# its own there. The first command of the chain writes $work/stage itself.
step() {
    "$@" < "$work/stage" > "$work/stage.next" || return 1
    mv "$work/stage.next" "$work/stage"
}

# lines FILE: how many lines the file holds
lines() {
    wc_out=$(wc -l < "$1") || return 1
    echo "${wc_out##* }"
}

# selects GREP-ARGUMENT...: grep, whose status 1 means only that no line matched
selects() {
    grep "$@"
    [ $? -le 1 ]
}

# table, meters, and chart draw the rows on standard input. Each fails when a command in it
# does. The input of a check is fixed, so there they also fail without any rows, because a
# command before them did. They end long pipelines, so they run one command at a time.

# table [COLUMN OPTION]...: align tab-separated rows and pick out the heading
table() {
    column -t -s "$tab" "$@" > "$work/table" || return 1
    if [ -n "$check" ] && [ ! -s "$work/table" ]; then return 1; fi
    sed -e "1s/.*/$bold&$reset/" -e 's/^/  /' "$work/table"
}

# meters: rows of NAME, PERCENT, and DETAIL become bars colored by how full they are
meters() {
    awk -F '\t' -v check="$check" -v size="$((width - 44))" -v low="$green" -v mid="$yellow" -v high="$red" \
        -v dim="$dim" -v reset="$reset" '{
        filled = int($2 * size / 100 + 0.5)
        if (filled > size) filled = size
        bar = ""
        for (i = 0; i < filled; i++) bar = bar "█"
        rest = ""
        for (; i < size; i++) rest = rest "░"
        color = $2 >= 85 ? high : $2 >= 60 ? mid : low
        printf "  %-10.10s %s%s%s%s%s %3d%%  %s\n", $1, color, bar, dim, rest, reset, $2, $3
    }
    END { if (check && !NR) exit 1 }'
}

# chart: rows of COUNT and LABEL become bars scaled to the largest count
chart() {
    awk -F '\t' -v check="$check" -v size="$((width - 48))" -v color="$cyan" -v reset="$reset" '
        { count[NR] = $1; label[NR] = $2; if ($1 > most) most = $1 }
        END {
            for (row = 1; row <= NR; row++) {
                filled = most ? int(count[row] * size / most + 0.5) : 0
                if (count[row] && !filled) filled = 1
                bar = ""
                for (i = 0; i < filled; i++) bar = bar "█"
                printf "  %-30.30s %8d %s%s%s\n", label[row], count[row], color, bar, reset
            }
            if (check && !NR) exit 1
        }'
}

# counted: the output of uniq -c as COUNT, a tab, and the line
counted() { sed -E "s/^ *([0-9]+) /\\1$tab/"; }

human() { numfmt --to=iec --suffix=B "$1"; }

# net COMMAND...: a step that waits on the network. timeout sends it TERM after `patience`
# seconds, and KILL 2 seconds later if it is still running.
patience=10
net() { timeout -k 2 "$patience" "$@"; }

# serve FILE: answer one HTTP request on the loopback interface and set `url` to reach it.
# nc names its port on its standard error once it listens, and reading that line is the
# signal to go on. Its standard error is a FIFO that the demo holds open on a descriptor of
# its own until it ends, so that nc's later lines neither block it nor end it. The FIFO is
# nc's first redirection, so the shell's message about a later one that fails is the line
# read, and the demo does not wait on a FIFO that no one opens. Without a port the demo ends,
# because a check must not go on to fetch something else. nc listens for `patience` seconds
# at most and is killed 2 seconds later, as net allows a step, and finish fails the demo if
# nc does not exit 0. A server is two processes, timeout and nc, because btest limits how
# many a case may have. Descriptors 3 to 9 leave room for seven.
servers=
held=2
serve() {
    mkfifo "$work/bound" || exit 1
    length=$(wc -c < "$1") &&
        printf 'HTTP/1.1 200 OK\r\nContent-Length: %s\r\nConnection: close\r\n\r\n' \
            "${length##* }" > "$1.response" &&
        cat "$1" >> "$1.response" || exit 1
    timeout -k 2 "$patience" nc -l -v 127.0.0.1 0 2> "$work/bound" < "$1.response" > /dev/null &
    servers="$servers $!"
    held=$((held + 1))
    eval "exec $held< \"\$work/bound\"" || exit 1
    rm "$work/bound"
    eval "read -r bound <&$held"
    port=${bound##*[: ]}
    case $port in
        '' | *[!0-9]*)
            echo "${self##*/}: nc did not listen${bound:+: $bound}" >&2
            exit 1 ;;
    esac
    url=http://127.0.0.1:$port/
}

# finish TEXT: the closing summary. The demo fails if any of its steps did, or any nc that
# served it a page. So does a check that does not come to `fixed`, the summary of its fixed
# input.
finish() {
    for server in $servers; do
        wait "$server" || fail "nc exited with status $?"
    done
    if [ -n "$check" ] && [ "$1" != "$fixed" ]; then fail "the summary is not: $fixed"; fi
    echo
    if [ "$failures" -eq 0 ]; then
        boxed "$bold$green" "$1"
        exit 0
    fi
    boxed "$bold$red" "$1" "Failed steps: $failures"
    exit 1
}
