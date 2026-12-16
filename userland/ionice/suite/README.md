# ionice cases

The daily options are `-c -n -p`. Full coverage adds `-P -t -u`.
The guest suite queries the calling task and uses absent IDs to check
selector errors and ignored set failures without changing a running
task's priority. Host tests check requests to change priorities and
the arguments forwarded to a command after a denied change.

For the syscall encoding see `tools/bcapture/ioprio.txt` and ionice(1).
Breenix stores and reports I/O priorities. The block layer does not
yet use them to order requests.
