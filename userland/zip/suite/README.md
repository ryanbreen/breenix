# zip cases

The GNU rows come from `bcapture --linux --cross-decode unzip` with the image and
zip package in `golden/ORACLE`.

The interface follows
[zip(1)](https://manpages.debian.org/trixie/zip/zip.1.en.html), and the archives
[PKWARE APPNOTE 6.3.10](https://pkware.cachefly.net/webdocs/casestudies/APPNOTE.TXT).
Rows that list an archive in `tree` compare it byte for byte. They use `-X` and files
too small to compress, so that no time zone, owner, or encoder shows. `deflate`,
`stream`, and `fast` record our own bytes after the reference's unzip has read them.

zip writes its diagnostics in forms of its own, which the goldens keep: a warning is
a tab and `zip warning: `, and an error is an empty line and `zip error: `, both on
standard output.

`move-missing` proves that a failure with `-m` leaves the files whole.
`tests/command.rs` holds what a capture cannot:

- logs (`-lf`, `-la`, and `-li`), which hold the time;
- `-FI`, since a fixture cannot hold a named pipe;
- `-h`, `-h2`, `-so`, `-L`, `-v` alone, and `-sc`, which print our own text or end with
  status 9;
- a failed `-T` with `-m`, where the reference stops on a memory error of its own;
- `-m` with a file that cannot be read, which the capture's superuser can always read;
- `-m` with a file that was replaced or extended after it was read. We keep it and end
  with status 18;
- the archive that `-FF` writes, which the reference leaves with mode 0600;
- splitting into several volumes, and joining them with `-s 0`, where the reference
  damages the data of an entry that crosses volumes;
- `-TT` with several volumes, which gets a path that has them all beside it;
- an archive that would replace one of its inputs, even an excluded one, or, with
  `-O`, the archive that it reads. We refuse it with status 15 or 16, and the
  reference loses the file;
- `-m` and `-y` with a link to the archive, which the new archive replaces. We leave
  the link out of the inputs, as we do the archive;
- an archive with the name of its own temporary file, which we refuse with status 15;
- a volume that cannot be placed. We put back what the others replaced.

The reference rejects `-AC`, `-AS`, and `-B` on Unix, and reads `-ic` as `-i c`.
We leave out `-e` and `-P`, whose old encryption is weak, and `-sp` and `-sb`, which
wait for someone to change a disk.
