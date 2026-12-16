#!/bin/sh
# Run in an isolated container with /work mounted as a one-page tmpfs,
# /pty = btest's bcapture-pty example and /editor = the static vi binary.
# The original owns the only page. A staged save cannot allocate another.
set -eu
cd /work
printf 'original\n' >doc
result=$(TERM=xterm /pty 2000 '[{"wait":"original","row":1,"col":1},
 {"send":"ichanged \u001b:wq\r"},
 {"wait":"No space left on device","row":24,"any_col":true},
 {"send":":q\r"},{"wait":"modified","row":24,"any_col":true},
 {"send":":e!\r:q"},{"wait":"original","row":1,"col":1},
 {"screen":true},{"send":"\r"},{"exit":true}]' /editor tty doc)
printf '%s\n' "$result"
case "$result" in
    "status 0
"*"1|original
"*) ;;
    *) exit 1 ;;
esac
{
    IFS= read -r line
    test "$line" = original
    if IFS= read -r extra || test -n "$extra"; then exit 1; fi
} <doc
test "$(printf '%s' .bu-lines-*)" = '.bu-lines-*'
