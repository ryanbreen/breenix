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

`terminal` writes a word to the terminal from its prompt. Standard error is
a separate stream in these records, so the screen would not otherwise show
that the shell is ready for the next key. The other terminal cases begin with
`exec 2>/dev/tty`, which puts the prompts and the vi-mode line on the screen.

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
- `kill` accepts signal names in either case, and with a `SIG` prefix. It has
  no names for real-time signals.
- The message for a command that a signal ended has no process ID or text.
- `jobs` forgets a job after it reports its end, and `wait` with the ID of
  such a job gives 127.
- vi mode writes a control character as `^X`, also a tab, and a malformed byte
  in octal. Control-W removes one word and the blanks after it.
- The history file has one line for each line of a command. A command of
  several lines is several entries when a later shell reads them.
- Arrays, `+=`, and the other extensions of the reference are absent.
