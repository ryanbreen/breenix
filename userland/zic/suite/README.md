# Historical comparison

From the repository root, build the debug binaries for zic, zdump, and
bcapture. Run `nice -n 15 python3 userland/zic/check_tzdata.py` with the
image recorded in `golden/ORACLE` available locally.

The check downloads tzdata 2025b, checks its SHA-256 digest, and reads
eight regional data files plus `backward`. The reference compiler runs
in a bcapture shell fixture so its output files can travel together in
an archive. The reference reader runs directly through bcapture. The
printed directory under `target` contains the inputs, captures, and
ORACLE records.

The two compilers must produce the same 597 names. For each name, compare
the two pipelines with `zdump -v` from year −500 through 2499, including
the clock limits. Compare stdout, stderr, and exit status byte for byte.
There are no RFC 8536 exceptions for this release. The shorter `-V` and
`-i` cases run both readers on Wonderland's files.

The zdump suite's synthetic `limits` fixture puts a spring change last
in North and an autumn change last in South. Both use recurring rules
for 2025. At the first second outside the UTC calendar, the reference
uses the last explicit type while the local calendar still fits.
