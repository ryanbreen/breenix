The archives in the fixtures were made by Wonderland's shar, or are a few lines
of shell written for the case. The goldens record what the reference unpacked
from them, so the suite also shows that GNU unshar reads our archives.

The lines that start an archive, that mark where to cut, and that look like C
were found by giving the reference a file with each kind of line, with a stand-in
`sh` that printed its input. The host tests in `src/scan.rs` hold the results.

Observed, and followed:

- The names of the files are printed when unshar ends, after what the archives
  print, unless standard output is a terminal.
- A file without an archive, and an archive that fails, leave the status at 0.
- A file that cannot be found is reported without the command's name, with
  status 66, and the other files are unpacked.

Different on purpose, and covered by host tests in `tests/cli.rs`:

- `-e` splits at `exit 0`, as the manual says. The reference always fails with
  a message about conflicting options.
- `-D` has the shell trace its commands, as the manual says. The reference
  accepts the option and does nothing.
- `-d` with a directory that cannot be used fails before any archive runs, with
  status 4, which the manual lists. The reference has the shell change
  directory, so the shell reports it, and the status is 0.
- Usage errors are in the form `unshar: message`. The reference prints its
  usage, and its messages name the installed program's path.
- `-R`, `-r`, and `.sharrc` files are not provided.
