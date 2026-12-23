# setfacl cases

The daily options are `-m -x -b -k -R -d -M --set`. Full coverage adds `-X
--set-file -n --mask -L -P --restore --test -v -h`. See
[setfacl(1)](https://man7.org/linux/man-pages/man1/setfacl.1.html).

The reference is acl 2.3.2's setfacl, a layer on the pinned Debian image
(`tools/bcapture/linux.Dockerfile`). Its tmpfs keeps no ACL, and a
Breenix case directory keeps none to start, so the cases are those whose
result is the same either way:

- `--test`, which prints the ACLs a change would make and changes
  nothing: each entry spelling, `X`, default entries and `-d`, the mask
  rules (`-n`, `--mask`, a given mask), removals, `--set`, `-b`, `-k`,
  commands that apply to the files after them, the walk, symbolic links,
  the ACL files of `-M`, `-X`, and `--set-file` (one from the standard
  input), `--restore`, and the ACLs the check refuses;
- the argument errors, each with the character where reading stopped;
- changes the permission bits can hold, which setfacl writes with chmod,
  and a default ACL for a regular file, which it refuses before writing.

Writing an ACL the mode cannot hold depends on the filesystem, so no case
does. The host tests (`cargo test -p setfacl`) cover edits of ACLs that
files keep, with the results the reference printed on a filesystem that
keeps them: the mask recalculated after a change or a removal, `-b`, `-k`,
`X`, the default ACL's base entries, and a removed mask. They also cover
the modes that `set-minimal` and `modify-minimal` write, which their
goldens (a silent success) cannot show; and, in one table, `--restore`
passing over a link under `-P`, whether it is the file or a directory on
the way, decoding an escaped name, refusing a regular file where the
backup names a directory, restoring (on Linux) a file it cannot read, writing both
ACLs when the first takes away search permission, and leaving a file as
it was when an ACL is refused. Another test fails each change of a
restore in turn, over a file that is not on disk, and checks that
everything is put back or that what could not be is reported. The table runs
each restore with `--test` too, and checks the ACLs it prints, or that it
prints nothing for a path it passes over. The rest
cover the usage errors, which bcapture leaves to be written by hand, and
the help and version output.
