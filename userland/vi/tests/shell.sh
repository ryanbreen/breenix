#!/bin/sh
# Mount the editor and bcapture-pty as in full-disk.sh, with a fresh /work.
set -eu
cd /work
printf 'one\ntwo\none more\nfour\n' >doc
# Check the child's actual tty, output on the main screen and a complete
# repaint after each acknowledgement, including the two pipe directions.
result=$(TERM=xterm /pty 3000 '[{"wait":"one","row":1,"col":1},
 {"send":":!stty -g >settings; echo hi; echo there\r"},
 {"wait":"hi","row":1,"col":1},{"wait":"there","row":2,"col":1},
 {"wait":"Press RETURN","row":3,"col":1},{"send":"\r"},
 {"wait":"one","row":1,"col":1},{"wait":"four","row":4,"col":1},
 {"send":":2w !cat\r"},{"wait":"two","row":4,"col":1},
 {"wait":"Press RETURN","row":5,"col":1},{"send":" "},
 {"wait":"one more","row":3,"col":1},
 {"send":":r !echo inserted; echo notice >/dev/tty\r"},
 {"wait":"notice","row":6,"col":1},{"wait":"Press RETURN","row":7,"col":1},
 {"send":"\r"},{"wait":"inserted","row":2,"col":1},
 {"wait":"four","row":5,"col":1},{"send":":q!\r"},{"exit":true}]' /editor tty doc)
printf '%s\n' "$result"
test "$(printf '%s\n' "$result" | head -1)" = 'status 0'
# Compare input, output, control and local flags to the initial PTY.
before=$(printf '%s\n' "$result" | sed -n 's/^before [^ ]* //p')
test "$(cut -d: -f1-4 settings)" = "$(echo "$before" | cut -d: -f1-4)"
