# readprofile cases

The daily options are `-p -m -v -a -i -b -s`. Full coverage adds `-M -r -n
-h -V`. See
[readprofile(8)](https://man7.org/linux/man-pages/man8/readprofile.8.html).

The reference is util-linux 2.41.5's readprofile in the pinned Debian image.
The container's kernel was booted without `profile=`, like Breenix, which
provides no /proc/profile at all, so the cases with no `-p` record the
missing buffer. `-M` and `-r` always write /proc/profile, whatever `-p`
names, so they record the same refusal.

The other cases read buffers from the fixture: little-endian counters with
sampling steps of 4, 8, 3, and 0, the same counters big-endian (detected,
or read natively with `-n`), a buffer too short for its map, and an empty
one, against symbol maps that cover named functions, a long name, a symbol
type that ends the text, lines before `_stext`, no `_stext`, and lines that
do not parse.

The host tests (`cargo test -p readprofile`) cover the default map, which
falls back from /boot/System.map to the map named for the kernel's
release; the words that `-M` and `-r` write to a buffer that exists; the
rounding of the load column; and the help and version output, which
bcapture does not record.
