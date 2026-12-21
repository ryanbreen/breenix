# Run as a bcapture fixture. Return the compiled files through stdout
# because a recorded output tree contains only metadata and digests.
set -eu
/usr/sbin/zic -d zones "$@"
exec tar --hard-dereference -C zones -czf - .
