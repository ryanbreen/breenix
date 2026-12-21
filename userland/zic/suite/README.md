# Historical comparison

From the repository root, build the debug binaries for zic, zdump, and
bcapture. Run `nice -n 15 python3 userland/zic/check_tzdata.py` with the
image recorded in `golden/ORACLE` available locally.

The check downloads tzdata 2025b, checks its SHA-256 digest, and reads
eight regional data files, `backward`, and `leapseconds`. The reference compiler runs
in a bcapture shell fixture so its output files can travel together in
an archive. The reference reader runs directly through bcapture. The
printed directory under `target` contains the inputs, captures, and
ORACLE records.

Build slim and fat trees with and without `-L leapseconds`. Each tree must
have the same 597 names as the reference. Check for missing footers directly
and compare fixed TZ strings byte for byte. Both readers can otherwise hide
an absent footer by using the last explicit type.

For each tree, run both readers over both compilers' files with `zdump -v`
from year −500 through 2499, including the clock limits. Compare stdout,
stderr, and exit status against the reference reader on the reference files.
The shorter `-V` and `-i` cases run both readers on Wonderland's slim files.

The `slim` suite cases share a western zone that starts recurring in 2007.
Before downloading tzdata, the host check runs the zic case and decodes
`out/West` to check the explicit transition, local types, leap records,
and recurring footer. Run just this check from the repository root with
`nice -n 15 python3 -c 'from pathlib import Path; from userland.zic.check_tzdata import check_slim; check_slim(Path("userland/zic/suite"))'`.

To generate the zdump fixture, put the two Leap records from the zic fixture
in `leaps`, run Wonderland's `zic -b slim -L leaps -d out -` with the zic
case's input, and encode `out/West` as hex. Capture both cases with
`bcapture --linux`. The verbose listing covers both leap seconds and
recurring changes after the explicit transition table ends.

The zdump suite's synthetic `limits` fixture puts a spring change last
in North and an autumn change last in South. Both use recurring rules
for 2025. At the first second outside the UTC calendar, the reference
uses the last explicit type while the local calendar still fits.
