#!/bin/sh
# Mount the editor and bcapture-pty as in full-disk.sh, with a fresh /work.
set -eu
cd /work
printf 'one\ntwo\n' >doc
# POSIX ex Asynchronous Events. Wait for command mode after each signal
# without sending an Escape that could hide a lost interrupt.
result=$(TERM=xterm /pty 2000 '[{"wait":"one","row":1,"col":1},
 {"send":"Ahello"},{"wait":"onehello","row":1,"col":1},
 {"signal":2},{"wait":"[Modified]","row":24,"col":1},
 {"send":":q!"},{"wait":":q!","row":24,"col":1},
 {"signal":2},{"wait":"[Modified]","row":24,"col":1},
 {"send":":wq\r"},{"exit":true}]' /editor tty doc)
printf '%s\n' "$result"
test "$(printf '%s\n' "$result" | head -1)" = 'status 0'
printf 'onehello\ntwo\n' | cmp - doc
