# Smoosh failures shared by psh, dash, and bash --posix

The Linux record at 95b4af46 (Breenix Wonderland's
`docs/portable/releases/95b4af46/shell-acid/linux-aarch64.json`) has 13 cases marked `fail` for each of the three shells. This is the
intersection of the failure lists, excluding rows marked `unspecified`.
The [case files](../../tests/shell-acid/smoosh/) supply the expectations.
An absent `.ec` requests success. An absent `.out` or `.err` leaves that
stream unchecked.

Each of these expectations either contradicts the standard or requires
one particular implementation choice. The shared failures do not establish
a defect common to the three shells. The judgments below concern portability
under [POSIX.1-2024 XCU chapter 2](https://pubs.opengroup.org/onlinepubs/9799919799/utilities/V3_chap02.html).
They leave the original scores intact.

## Control flow and jobs

* **`builtin.break.nonlexical` — extension required.** XCU 2.15 `set` does
  not require the option `nonlexicalctrl`. An unrecognized option to this
  directly invoked special built-in ends a script under 2.8.1, before the
  first iteration. Even without that line, 2.15 `break` leaves it unspecified
  whether a loop around the call encloses the function's `break 5`. The
  expected single line `0` assumes it does.
* **`builtin.continue.nonlexical` — extension required.** The same option
  fails first. XCU 2.15 `continue` uses the enclosure rules of `break`.
  Skipping both the rest of the function and the caller's `echo after`
  requires a jump to a loop outside the function's lexical scope.
* **`builtin.kill.jobs` — nonportable job and timing assumptions.**
  XCU 2.9.3.1 permits a shell to assign job numbers even with job control
  off. [kill, OPERANDS](https://pubs.opengroup.org/onlinepubs/9799919799/utilities/kill.html)
  permits those IDs to designate individual processes. The case exits 3
  on precisely that success. Its second half assumes `set -m` can enable
  terminal job control in a session without a controlling terminal, reuses
  fixed job numbers, and imposes a three-second wall-clock bound. XCU 2.11
  specifies no such deadline.

## Errors in built-ins

* **`builtin.times.ioerror` — over-specific error check.** With PIPE
  ignored, `times` writes to a pipe whose reader has exited. XCU 2.15
  `times` requires a positive error status. Status 1 qualifies. The case
  requires 2 and an exact diagnostic beginning with the name of Smoosh.
  XCU 1.4 STDERR does not prescribe that wording. Invoking it through
  [command](https://pubs.opengroup.org/onlinepubs/9799919799/utilities/command.html)
  removes the special built-in's fatal-error behavior (2.8.1, note 1).
* **`builtin.trap.exitcode` — incorrect success status.** The INT action
  directly invokes `set -o bad@option`. XCU 2.15 `set` requires a positive
  status for an invalid option, and 2.8.1 requires termination for this
  special built-in error in a script. Termination interrupts the action
  before it can restore the successful status of `kill`.
* **`builtin.trap.subshell.loud2` — incorrect continuation.** The same
  fatal INT action prevents the subsequent `echo HUH` and installation of
  the EXIT action. Neither expected line follows. XCU 2.12 defers the
  action during a foreground command, and 2.8.1 still applies when it runs.
  Even if execution reached the final `false`, the normal EXIT action
  would preserve failure.

## EXIT actions and function returns

XCU 2.15 `trap` restores the pre-action value of `$?` on normal completion.
The EXIT action runs in the environment left by the last command.
[sh, EXIT STATUS](https://pubs.opengroup.org/onlinepubs/9799919799/utilities/sh.html)
gives normal end of input the effect of an operandless `exit`. An explicit
`exit` that terminates the action itself is a different case.

* **`builtin.trap.subshell.false.exit` — incorrect status 1.** Installing
  the trap succeeded. The failing subshell suppresses `echo BUG` in the
  AND list (2.9.3.3). Its failure does not replace the outer status 0.
* **`builtin.trap.subshell.true.ec1` — incorrect status 0.** The script
  ends with `false`. The successful subshell suppresses the OR branch
  (2.9.3.4), and the outer status remains 1.
* **`builtin.trap.subshell.loud` — incorrect outer status.** The script
  again ends with `false`. Inside `(:; exit)`, the colon succeeds and the
  operandless exit ends the inner subshell (2.9.4.1 and 2.15 `exit`).
  It does not end the enclosing trap action, so the AND branch can print
  `WEIRD`. Regardless of that output, the expected outer success is wrong.
* **`semantics.return.trap` — incorrect status 0.** The function body is
  a subshell. Its `return 5` ends the function body before `echo BAR`.
  The EXIT action prints `FOO`, preserving 5. XCU 2.15 `return` specifies
  the explicit status, and 2.9.5 passes the function's status to its caller.

## Interactive input

* **`semantics.interactive.expansion.exit` — overly narrow recovery rule.**
  Under XCU 2.6.2, `${x?word}` with unset `x` diagnoses the error. XCU
  2.8.1 requires an interactive shell to stop processing the offending
  command and stay interactive. XCU 2.9 includes a list among the forms of
  command. The case assumes recovery at the next semicolon within the
  same list supplied to `-ic`. Discarding that list leaves no more input
  from `-c`. Failure to print `hello` here does not demonstrate that a
  shell would exit with another input command available.
* **`sh.interactive.ps1` — over-specific stderr.** XCU 2.5.3 `PS1`
  requires the expanded prompt on standard error before reading a command.
  [sh, STDERR](https://pubs.opengroup.org/onlinepubs/9799919799/utilities/sh.html)
  makes an explicit allowance for interactive output. A prompt followed
  by an exit message or accompanied by a terminal diagnostic fails the
  exact comparison even when the prompt was correct.
* **`sh.ps1.override` — over-specific stderr in two sessions.** The
  default prompt under 2.5.3 is a dollar sign and a space, with an exception
  for privileged users. The second session supplies its own `PS1`. The case
  requires exactly three prompts per session and no other stderr bytes.
  XCU `sh` OPTIONS makes `-i` interactive even on a here-document. Its
  STDERR rule permits extra interactive output. A wrong default prompt
  would be a separate issue for an individual shell.
