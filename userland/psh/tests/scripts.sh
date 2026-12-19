#!/bin/sh
# Run the #!/bin/sh test scripts of userland/ with psh as /bin/sh, in the
# pinned reference image. Each one gets its own container.
# usage: scripts.sh BINARIES [IMAGE]
# BINARIES is the release directory of a static Linux build of the packages
# psh, bunzip2, bzcat, bzip2, ed, ex, gzip, lsipc, start-stop-daemon, tload,
# uudecode, and vi, with btest's example bcapture-pty.
# The scripts of btest/ need Breenix. `bdev test` runs its bootstrap there.
set -u
bins=$(cd "$1" && pwd) || exit 2
image=${2:-breenix-bcapture-linux}
userland=$(cd "$(dirname "$0")/../.." && pwd) || exit 2
failed=0

# run NAME UID WORK-SIZE SCRIPT [ARGUMENT]...
run() {
    name=$1 uid=$2 size=$3
    shift 3
    # The check keeps the image's own shell from passing in psh's place.
    if log=$(docker run --rm --network none --tmpfs "/work:mode=1777,exec,size=$size" \
        -v "$bins:/bins:ro" -v "$userland:/userland:ro" \
        -v "$bins/ed:/ed:ro" -v "$bins/ex:/ex:ro" -v "$bins/vi:/editor:ro" \
        -v "$bins/examples/bcapture-pty:/pty:ro" "$image" /bin/bash -c '
            set -e
            cp /bins/psh /usr/bin/psh
            ln -sf /usr/bin/psh /bin/sh
            /bin/sh --version | grep -q "^psh "
            uid=$1
            shift
            exec setpriv --reuid="$uid" --regid="$uid" --clear-groups "$@"
        ' run "$uid" "$@" 2>&1 </dev/null); then
        echo "pass $name"
    else
        echo "FAIL $name"
        printf '%s\n' "$log"
        failed=1
    fi
}

run bzip2 0 64m /bin/sh /userland/bzip2/test-files.sh
for case in hangup fallback stale current term cancel; do
    run "ed $case" 65534 1m /bin/sh /userland/ed/tests/signals.sh "$case"
done
run gzip 0 1m /bin/sh /userland/gzip/tests/ownership.sh /bins/gzip
run lsipc 65534 1m /bin/sh /userland/lsipc/check-populated.sh /bins/lsipc
run start-stop-daemon 0 1m /bin/sh /userland/start-stop-daemon/tests/lifecycle.sh /bins/start-stop-daemon
run tload 65534 1m /bin/sh /userland/tload/check-scale.sh /bins/tload
run uudecode 65534 1m /bin/sh /userland/uudecode/test_paths.sh /bins/uudecode
run 'vi full-disk' 0 4096 /bin/sh /userland/vi/tests/full-disk.sh
run 'vi interrupt' 0 1m /bin/sh /userland/vi/tests/interrupt.sh
run 'vi shell' 0 1m /bin/sh /userland/vi/tests/shell.sh
exit "$failed"
