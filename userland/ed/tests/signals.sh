#!/bin/sh
# Run each case in a fresh /work with static /ed, /ex and /pty as in
# vi/suite/README.md. Check the actual files after the PTY is gone.
# Signal numbers per signal(7), interrupt byte per termios(3).
set -eu
cd /work
export TERM=xterm
HOME=$(printf 'home\377')
export HOME
mkdir "$HOME"
printf 'one\ntwo\377\n' >original
cp original doc

case $1 in
    hangup|fallback|stale|current)
        target=ed.hup
        if [ "$1" = stale ]; then
            HOME=$PWD
            printf 'OLD\n' >ed.hup
            ln ed.hup previous
        elif [ "$1" = current ]; then
            mv doc ed.hup
            ln -s ed.hup doc
            target=$HOME/ed.hup
        elif [ "$1" = fallback ]; then
            mkdir ed.hup
            target=$HOME/ed.hup
        fi
        /pty 3000 '[{"wait":">","row":2,"col":1},
          {"send":"1d\r"},{"wait":">","row":3,"col":1},
          {"send":"q\r"},{"wait":">","row":5,"col":1},
          {"signal":1},{"exit":true}]' /ed tty -p '>' doc >capture
        grep -Fx 'status 0' capture || { cat capture; exit 1; }
        cmp original doc
        printf 'two\377\n' | cmp - "$target"
        if [ "$1" = stale ]; then printf 'OLD\n' | cmp - previous; fi
        if [ "$1" = hangup ]; then test ! -e "$HOME/ed.hup"; fi
        ;;
    term)
        # POSIX ex, Asynchronous Events: SIGTERM has SIGHUP semantics.
        /pty 3000 '[{"wait":":","row":1,"col":1},
          {"send":"1d\r"},{"wait":":","row":3,"col":1},
          {"signal":15},{"exit":true}]' /ex tty doc >capture
        grep -Fx 'status 1' capture || { cat capture; exit 1; }
        cmp original doc
        printf 'two\377\n' | cmp - ed.hup
        ;;
    cancel)
        # Signal the process directly with an unfinished destructive command.
        # Unlike a terminal-generated interrupt this leaves input queued.
        /pty 3000 '[{"wait":":","row":1,"col":1},
          {"send":"1d\r"},{"wait":":","row":3,"col":1},
          {"send":"q!"},{"wait":":q!","row":3,"col":1},
          {"signal":2},{"wait":":","row":4,"col":1},
          {"send":"wq\r"},{"exit":true}]' /ex tty doc
        printf 'two\377\n' | cmp - doc
        ;;
    *) exit 2 ;;
esac
