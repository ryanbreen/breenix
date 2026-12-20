# The POSIX battery

Each case covers one part of POSIX.1-2024 XCU chapter 2 or of the built-in
utilities it names. The `gnu` rows come from `bcapture --linux`, which runs
`bash --posix` (the package version is in `golden/ORACLE`) as a black box.
Most cases read their script from `inputs/ID.in` on standard input.

The `manual` rows are help, the version, psh's own usage lines, job lines,
terminal sessions, and the cases whose reference status is 126, 127, or a
signal. bcapture does not record those, because the container can also
cause them. The messages and statuses of `script-missing`, `script-directory`,
and `fatal-exec` are the reference's own.

`explicit-path` combines the spelling both dash and bash --posix use for
`type bin1/zz` (XCU type leaves the format open) with XCU command's
absolute path requirement for `-v` and `-V`, even after `unset PWD`.

`terminal` writes a word to the terminal from its prompt. Standard error is
a separate stream in these records, so the screen would not otherwise show
that the shell is ready for the next key. The other terminal cases begin with
`exec 2>/dev/tty`, which puts the prompts and the vi-mode line on the screen.

psh is also `/bin/sh` and `/bin/ash`. Each command that starts `/bin/sh` has a
case in its own suite: chroot, dc, flock, gawk, script, sed, split, top, and
watch. `../tests/scripts.sh` runs the `#!/bin/sh` test scripts of `userland/`
with psh as `/bin/sh` in the reference image.

psh differs from the reference on purpose in these places, which the cases
leave out or avoid.

- An expansion error or an assignment to a read-only variable exits with 1.
  The reference gives 127 after `-c`.
- A command substitution leaves `$?` alone, as POSIX.1-2024 2.5.2 says. In the
  reference, a later word of the same command sees the substitution's status.
- The redirections of an ordinary command come before its assignments are
  expanded, and an expansion error in one ends the script, as 2.9.1.1 and
  2.8.1 say. The reference expands in the other order, and for an external
  command in the child.
- An unquoted `$*` drops empty parameters whatever `IFS` is.
- `cd ""` is an error, as POSIX.1-2024 requires.
- `unset` refuses a name that is not valid.
- An operand that `export`, `readonly`, or `unset` refuses ends the script,
  as 2.8.1 says.
- `umask` accepts `u`, `g`, and `o` as permissions, as in `umask g=u`.
- A command found through a relative directory in `PATH` is not remembered,
  since `cd` would change its meaning.
- `continue` in the condition of `until` tests the condition again.
  The reference ends the loop there.
- A here-document's delimiter can use `$'...'`, as 2.7.4 allows.
- Bytes that are not UTF-8 appear as they are in messages and traces.
- Job lines have the format of POSIX `jobs`, such as `Stopped (SIGSTOP)` and
  `Done(3)`. The `&` of a background job is not part of its text.
- A foreground job that stops ends the rest of its command line, also in a
  script with `set -m`. Its status is 128 plus the signal, also for a pipeline.
- In a function that a trap's action calls, `exit` without an operand uses the
  status from before the trap, as 2.15 says, and `return` uses the function's.
- An action that runs because of a command after `!` sees the status from
  before the inversion.
- A signal that was ignored when a script started stays ignored, and `trap`
  does not list it.
- `trap` in a subshell lists the actions from just before that subshell, as
  2.15 says. In a subshell of a subshell, and in `(trap) | cat`, those are only
  the ignored signals. The reference lists the actions of the main shell.
- SIGQUIT keeps its default action in a script.
- `kill` accepts signal names in either case, and with a `SIG` prefix.
- `trap` with one operand that names a condition resets it, as other shells
  named `sh` do. The reference calls it a usage error.
- The shell's children start with SIGINT and SIGQUIT ignored when they run in
  the background without job control. In the reference, a signal that comes
  just after the fork can still end them.
- `getopts` gives 2 for a name that is not valid, since 1 is the end of the
  options.
- `cd` exports `PWD` and `OLDPWD` also after `unset` removed them, since POSIX
  has it set the environment variable.
- The message for a command that a signal ended has no process ID or text.
- `jobs` forgets a job after it reports its end, and `wait` with the ID of
  such a job gives 127.
- vi mode writes a control character as `^X`, also a tab, and a malformed byte
  in octal. Control-W removes one word and the blanks after it.
- In the history file, each line of a command after its first starts with a
  NUL, so a later shell reads the command as one. The reference writes the
  lines as they are, and then reads each one as a command.
- `fc` does not run a here-document that has no end. The reference runs it
  with the text up to there, as it does in a script.
- A command of several lines from the history is one command again, from `fc`
  and from vi mode. If it would end before its last line, for example because
  the alias with its `<<` is gone, that is an error, and the shell does not run
  it. The reference runs the other lines as commands. Lines that an editor
  changed are new text, and so is a command that vi mode changed.
- The history, and the lists of `fc`, keep a command of several lines as it
  was typed. The reference joins the lines with `;`.
- `fc -s old=new` changes the first `old` only, as POSIX says. The reference
  changes each one. A second `old=new` is an operand, and so an error.
- The argument of `fc -e` is the name of one utility, as POSIX says, so it
  can have blanks. The reference reads it as shell text. `FCEDIT` is shell
  text in both.
- `fc` writes the commands that it runs only with `set -v`, since POSIX keeps
  its standard error for diagnostics. The reference writes them each time.
- `fc -r` with a `first` that is newer than `last` lists from old to new.
- A number that is out of range names the nearest command in `fc -l` and in
  an edit. For `fc -s`, and for an edit of one command, it is an error.
- A `)` in a command substitution inside `$((` does not end the expression.
  The reference takes `$(( $(case a in a) echo 2;; esac) + 1 ))` for a command.
- In `[[`, the reference names an operator or a newline in another way after
  `syntax error near`, and writes one more line when the input ends.
- The built-in `printf` follows the shells, and the command `printf` follows
  GNU. Only the built-in pads `%b` and `%q`, ignores a flag that has no use,
  and takes a quote alone as 0. Neither takes an empty operand as a number,
  since POSIX wants a diagnostic for it. The reference takes it as 0.
- `local` without a name has no output. The reference lists the names with
  `declare`, which psh does not have.
- `read` has the options `-d`, `-n`, `-p`, `-r`, `-s`, `-t`, and `-u`. The
  reference also has `-a`, `-e`, `-i`, and `-N`.
- `unset` of a name that is local leaves it unset until the function ends,
  also for the commands that it runs.
- A login shell (`-l`, or a name that begins with a hyphen) runs
  `/etc/profile` and `$HOME/.profile`, as bash(1) describes for a shell whose
  name is `sh`. The reference runs with `--posix`, where it does not.
- `BASH_REMATCH` is the only name that takes a subscript. Arrays, `+=`, and
  the other extensions of the reference are absent.
