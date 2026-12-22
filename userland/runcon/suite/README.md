# runcon cases

The daily options are `-t -c`. Full coverage adds `-u -r -l --help
--version`. See [runcon(1)](https://man7.org/linux/man-pages/man1/runcon.1.html).

The reference is coreutils 9.7's runcon in the pinned Debian image, whose
kernel runs without SELinux, as Breenix does. It never runs the command:
with nothing to run it fails to read the current context, and with a
command it says it may be used only on a SELinux kernel, naming itself as
invoked. Every failure exits with status 125, which bcapture accepts from
runcon alone, since any other 125 would be the container's own failure.
The cases cover each option, options after the command, `--`, and a
command that does not exist.

The host tests (`cargo test -p runcon`) cover the help and version output,
which bcapture does not record, and a kernel that keeps a context, where
runcon prints it, or refuses the change because this build cannot make it.
