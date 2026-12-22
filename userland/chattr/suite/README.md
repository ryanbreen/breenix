The reference is e2fsprogs 1.47.2's chattr in the pinned Debian image, on
the capture container's tmpfs, which keeps few flags: the cases set and
clear d and A, and record the reference's refusals of i and of a version
number.
The captured cases record only that the reference was silent and
succeeded, so host tests (`cargo test -p chattr`) check what each mode
leaves on the file: +d, -d on a file that has d, =d, and -R +d on the
directory and its child. They also cover the `=` mode's kept flags, the
verbose line, the refusals that print this command's own usage (an
unknown letter, no file, a bad project number), and macOS's refusal of
the letters it cannot keep, removals included. bcapture refuses usage
text, so those refusals have no reference golden.

One case is manual. `immutable` is the reference's own output, which
bcapture would take for a sandbox refusal: setting i needs
CAP_LINUX_IMMUTABLE, which the container drops.

macOS maps only d, i, and a to st_flags, and its i would leave the replay
root undeletable, so `immutable`, `quiet`, and `no-atime` are declared
unsupported there. Breenix keeps i, a, and d, with root for i and a
(need K35); its refusals of the other letters land as the kernel answers.
