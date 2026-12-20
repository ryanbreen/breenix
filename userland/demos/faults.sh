#!/bin/sh
# Break one thing at a time around the demos, and see that each demo notices. linux.py
# runs this in the Linux image with the shell that runs the demos as the arguments.
#
# A stub goes ahead of the real command on PATH. One that records writes to $area/calls.
failed=0
tools=$PATH

# fresh: an empty area to work in, with no stubs
fresh() {
    area=$(mktemp -d)
    mkdir "$area/bin" "$area/tmp"
    cd "$area" || exit 1
}

# stub NAME LINE...: a command that does this instead
stub() {
    name=$1
    shift
    { echo '#!/bin/sh'; printf '%s\n' "$@"; } > "$area/bin/$name"
    chmod 755 "$area/bin/$name"
}

# demo SCRIPT [ARGUMENT]...: run one, keeping its output and status
demo() {
    script=$1
    shift
    PATH=$area/bin:$tools TMPDIR=${scratch-$area/tmp} area=$area \
        timeout 20 $shell "/demos/$script" "$@" > "$area/out" 2>&1 < /dev/null
    status=$?
}

# so TEXT COMMAND...: the case passes if the command does
so() {
    text=$1
    shift
    "$@" && return
    failed=$((failed + 1))
    echo "FAIL: $text (exit status $status)"
    sed 's/^/    /' "$area/out" | tail -n 12
}

shell=$*
status=0

# The box's user is an ordinary one, so the reference has to be one too.
fresh
: > "$area/out"
so "the demos run as an ordinary user" [ "$(id -u)" -ne 0 ]

# The logs: reading one must never ask for more privilege.
fresh
stub sudo 'echo "sudo $*" >> "$area/calls"' 'exit 1'
echo 'sshd[1] refused' > /var/log/open.log
echo hidden > /var/log/auth.log
chmod 0 /var/log/auth.log
demo demo-logs
so "demo-logs leaves sudo alone" [ ! -e "$area/calls" ]
so "a default log it cannot read is reported" grep -q 'auth.log.*not readable' "$area/out"
so "and the rest are still read" [ "$status" -eq 0 ]
demo demo-logs /var/log/auth.log
so "demo-logs leaves sudo alone for a named log" [ ! -e "$area/calls" ]
so "a named log it cannot read is a failure" [ "$status" -eq 1 ]

[ "$failed" -eq 0 ]
