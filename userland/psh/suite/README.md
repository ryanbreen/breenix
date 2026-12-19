# The POSIX battery

Each case covers one part of POSIX.1-2024 XCU chapter 2 or of the built-in
utilities it names. The `gnu` rows come from `bcapture --linux`, which runs
`bash --posix` (the package version is in `golden/ORACLE`) as a black box.
Most cases read their script from `inputs/ID.in` on standard input.

The `manual` rows are help, the version, psh's own wording for options it
refuses, prompts, and the cases whose reference status is 126 or 127.
bcapture does not record those two, because the container can also cause
them. The messages and statuses of `script-missing`, `script-directory`,
and `fatal-exec` are the reference's own.

`terminal` writes a word to the terminal from its prompt. Standard error is
a separate stream in these records, so the screen would not otherwise show
that the shell is ready for the next key.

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
- Arrays, `+=`, and the other extensions of the reference are absent.
