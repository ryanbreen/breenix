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

# fails NAME STATUS PATTERN: NAME exits with STATUS when its arguments match the case
# pattern, and is the real NAME for the other calls
fails() {
    stub "$1" "case \"\$*\" in $3) exit $2 ;; esac" "exec env PATH=\"\${PATH#*:}\" $1 \"\$@\""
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

# The logs: reading one must not ask for more privilege.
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

# The audit: a directory's name must not become part of find's expression.
for name in -delete -print '!'; do
    fresh
    mkdir -p "$area/reports" "$area/./$name"
    for file in "$area/reports/tool" "$area/./$name/tool"; do
        echo tool > "$file"
        chmod 4755 "$file"
    done
    demo demo-users reports "$name"
    so "demo-users $name keeps the tree" [ -e "$area/reports/tool" -a -e "$area/./$name/tool" ]
    so "demo-users $name audits both directories" grep -q ' 2 set-ID programs' "$area/out"
done

fresh
mkdir "$area/odd"
echo text > "$area/odd/-C"
demo demo-disk odd
so "demo-disk reads a file that is named like an option" \
    grep -q 'Largest is .*, 1 link, 5 bytes' "$area/out"
so "demo-disk writes nothing beside it" [ "$(ls -A "$area/odd")" = -C ]

# The loopback page: without one, a check must not reach for a live address.
for script in demo-network demo-text; do
    for broken in mkfifo nc; do
        fresh
        stub curl 'echo "curl $*" >> "$area/calls"' 'exit 1'
        stub "$broken" 'echo "refused" >&2' 'exit 1'
        demo "$script" --check
        so "$script fetches nothing without $broken" [ ! -e "$area/calls" ]
        so "$script fails without $broken" [ "$status" -eq 1 ]
    done
    # An nc that ends without a word must end the check too, not leave it waiting.
    fresh
    stub nc 'exit 1'
    demo "$script" --check
    so "$script fails when nc exits silently" [ "$status" -eq 1 ]
    # So must one that ignores TERM and stays silent.
    fresh
    stub nc "trap '' TERM" 'exec sleep 60'
    demo "$script" --check
    so "$script fails when a silent nc ignores TERM" [ "$status" -eq 1 ]
    # nc's own status counts, even when the page arrived.
    fresh
    stub nc 'env PATH="${PATH#*:}" nc "$@"' 'exit 7'
    demo "$script" --check
    so "$script fails when nc serves the page and exits 7" [ "$status" -eq 1 ]
done

# A fetch that fails is reported as one, and its line is not read as the page's status.
fresh
stub curl 'exit 7'
demo demo-network --check
so "demo-network reports a failed fetch" grep -q '✗ fetch 1 of http://127\.0\.0\.1:' "$area/out"

# An account that may not send echo requests is told so, and that step is skipped. linux.py
# leaves this run's groups out of ping_group_range, as a box leaves its user's out.
fresh
stub dig 'exit 9'
stub host 'exit 9'
stub curl 'exit 7'
stub ping 'echo "ping: socket: Operation not permitted" >&2' 'exit 2'
demo demo-network example.com
so "demo-network skips echo requests that this account may not send" \
    grep -q '^  Echo requests  *skipped' "$area/out"
so "and does not count the skip as a failure" \
    [ "$(grep -c 'does not answer echo requests' "$area/out")" -eq 0 ]
# Only ping's own refusal is skipped. A ping that cannot even run is a failure.
fresh
stub dig 'exit 9'
stub host 'exit 9'
stub curl 'exit 7'
stub ping "echo \"timeout: failed to run command 'ping': Permission denied\" >&2" 'exit 126'
demo demo-network example.com
so "demo-network fails a ping that cannot run" grep -q 'does not answer echo requests' "$area/out"

# Without a name the demo stays on this box: it asks no name server, and fetches its pages
# from nc on the loopback alone. Echo requests pass or are skipped, so the run passes.
fresh
stub dig 'echo "dig $*" >> "$area/calls"' 'exit 1'
stub host 'echo "host $*" >> "$area/calls"' 'exit 1'
stub curl 'printf "%s\n" "$*" >> "$area/fetched"' 'exec env PATH="${PATH#*:}" curl "$@"'
demo demo-network
so "demo-network with no name asks no name server" [ ! -e "$area/calls" ]
so "and fetches three times" [ "$(grep -c . "$area/fetched")" -eq 3 ]
so "each time from the loopback" [ "$(grep -c -v ' http://127\.0\.0\.1:[0-9][0-9]*/$' "$area/fetched")" -eq 0 ]
so "and passes" [ "$status" -eq 0 ]

# The index hands its options on.
fresh
stub dig 'echo "dig $*" >> "$area/calls"' 'exit 1'
stub ping 'echo "ping $*" >> "$area/calls"' 'exit 1'
demo demos --check network
so "demos --check network stays off the network" [ ! -e "$area/calls" ]
so "demos --check network passes" [ "$status" -eq 0 ]

# The scratch area: the commands a demo runs put their own files in it.
fresh
stub sort 'echo "$TMPDIR" >> "$area/calls"' 'exec env PATH="${PATH#*:}" sort "$@"'
demo demo-logs --check
so "sort spills inside the scratch directory" [ "$(sort -u "$area/calls" | grep -c "^$area/tmp/.")" -eq 1 ]
so "which is gone afterward" [ -z "$(ls "$area/tmp")" ]
fresh
mkdir "$area/sample"
echo one > "$area/sample/one"
scratch=.
demo demo-backup sample
unset scratch
so "a relative TMPDIR works" [ "$status" -eq 0 ]
so "a relative TMPDIR is left clean" [ "$(ls "$area" | tr '\n' ' ')" = 'bin out sample tmp ' ]

# A check fails when a command that it demonstrates does.
while read -r script commands; do
    for command in $commands; do
        fresh
        stub "$command" 'exit 1'
        demo "$script" --check
        so "$script --check fails without $command" [ "$status" -ne 0 ]
    done
done <<'END_OF_LIST'
demos column sed
demo-backup find sort xargs sha256sum tar pv xz
demo-compress gzip bzip2 xz lzop cmp
demo-dashboard column numfmt ps ss sort uniq vmstat
demo-disk column du file find head numfmt sort stat uniq xargs
demo-jq column ip jq lscpu tail tree
demo-logs column grep sort uniq
demo-network column curl nc ss
demo-patch cmp diff diff3 patch
demo-signals pgrep timeout
demo-text column comm curl join sort tr uniq
demo-tmux cal htop tmux
demo-users column find getent sort stat xargs
END_OF_LIST

# One failing call among others of the same command fails the check too. Each line is the
# demo, the command, the status it fails with, and the case pattern of the failing call.
while read -r script command code pattern; do
    fresh
    fails "$command" "$code" "$pattern"
    demo "$script" --check
    so "$script --check fails when only $command $pattern does" [ "$status" -eq 1 ]
done <<'END_OF_LIST'
demos sed 1 */demos/demo-logs*
demo-disk find 1 *-mtime*
demo-disk find 1 *-links*
demo-disk touch 1 *
demo-disk gzip 1 *
demo-logs grep 2 *-i\ -c\ warn*
demo-logs numfmt 1 *
END_OF_LIST

[ "$failed" -eq 0 ]
