# ZIP inputs

Format fields follow [PKWARE APPNOTE 6.3.10](https://pkware.cachefly.net/webdocs/casestudies/APPNOTE.TXT),
sections 4.3 through 4.6 and 5.8. The command interface follows
[unzip(1)](https://manpages.debian.org/trixie/unzip/unzip.1.en.html).
The board's daily and full sets both count `-l`, `-d`, `-o`, `-q`, `-j`, and `-p`.

The GNU rows and their tree records come from `bcapture --linux` with the
image and unzip package in `golden/ORACLE`. The same image supplied the
input streams through separate captures of zip 3.0-15+deb13u1 and
xz-utils 5.8.1-1+deb13u2. The payload is the ten bytes
`427265656e697800ff0a` repeated 64 times. Files have mode 0751 and
mtime 946684800. The directory has mode 0755.

| Fixture | Command producing the archive bytes |
| --- | --- |
| mixed | `zip -q - src/ src/text café` with the payload in src/text and 00 fe in café |
| stored | `zip -q -0 - src/text` |
| bzip | `zip -q -Z bzip2 - src/text` |
| zip64 | `zip -q - -` with the payload on stdin |

The pipe captures exercise data descriptors. The last uses Zip64 local
sizes with a conventional end record. Times taken from the capture
environment are outside the assertions.

The manual rows cover behavior the reference cannot supply. Method 95
wraps the output of `xz -c`. Method 14 uses `xz --format=lzma -c`,
replacing the standalone size with APPNOTE's version and property length
and setting the end-marker bit. Both must recover the stored golden.
The refusal rows set the method or encryption bit in both headers.
The seeded cases mutate a stored member on stdin. The flip seed selects
payload bytes, and the length mutation changes the local unpacked size.
The native case selects and extracts the two-byte name 61 ff verbatim.
The pinned unzip returned success but left that byte path missing.

Run the independent Zip64, descriptor, and hostile extraction checks
with `python3 userland/crates/bu-archive/zip_host.py PATH_TO_BUILT_UNZIP`.
