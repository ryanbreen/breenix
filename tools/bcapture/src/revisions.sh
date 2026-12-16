# The only inputs are read-only, numbered pairs from history.py.
for pair in /fixture/pair-*; do
    cd "$pair" || exit 125
    status=0
    /usr/bin/timeout -s KILL 5s /usr/bin/diff -u -L a -L b a b > /tmp/delta || status=$?
    test "$status" -le 1 || exit 125
    printf '%s %s\n' "$status" "$(wc -c < /tmp/delta)"
    cat /tmp/delta || exit 125
done
