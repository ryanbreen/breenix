# Emit one validated record per invocation. Keep process counts, and ignore
# volatile IDs and timestamps. Every header must precede a nonempty listing
# that holds the worker and the ps it started.
function finish() {
    if (count < 1 || !parent || !self) bad = 1
    print count
}
kind == "ps" {
    if ($1 == "UID") {
        if (seen) finish()
        $1 = $1
        if ($0 != "UID PID PPID C STIME TTY TIME CMD") bad = 1
        seen++
        count = parent = self = 0
    } else {
        if (!seen || NF < 8 || $2 !~ /^[0-9]+$/ || $3 !~ /^[0-9]+$/) bad = 1
        if ($2 == shell) parent = 1
        if ($3 == shell && /ps -ef$/) self = 1
        count++
    }
    next
}
kind == "date" {
    if ($0 !~ /^[1-9][0-9]*$/ || $0 + 0 < start || $0 + 0 > end || $0 + 0 < last) bad = 1
    last = $0 + 0
    seen++
    print "epoch"
    next
}
kind == "mktemp" {
    if ($0 !~ /^temp\.[A-Za-z0-9]{10}$/ || files[$0]++) bad = 1
    seen++
    print "created"
}
END {
    if (kind == "ps") finish()
    if (bad || seen != 500) exit 1
}
