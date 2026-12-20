# sysctl cases

Run this privileged suite only on the dedicated development VM, under
the deployment lock, with `BTEST_ALLOW_ROOT=sysctl`. Check that
`/proc/sys/kernel/domainname` matches the boot default on the last line
of [the input file](inputs/config.in). The command and stdin cases write a temporary value and restore
that default within the same invocation. Verify the file again before
releasing the lock, including on a failed run.

The Linux reference container cannot change UTS fields. Four manual
cases check those writes and Breenix's own help. Four more manual cases,
named `tree-`, run unprivileged on macOS, Linux, and Breenix:
`BREENIX_SYSROOT` points sysctl at the recorded tree in
[fixtures/tree.json](fixtures/tree.json), so `-a`, `-n`, `-w`, and `-p`
read and write that copy, not the live system. The other cases use
`bcapture --linux`. The system case restricts writes to a nonexistent key.
The host test uses a private tree to check actual configuration precedence.

The daily options are `-a -w -p -n`. Full coverage adds
`-e -N -q -b -r -A -d -f -X -o -x --system`. The plan lists 16 spellings
for 15 options. Count the two compatibility no-ops together.
