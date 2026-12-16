# bu-regex

Compile a UTF-8 pattern with `Regex::new(pattern, Options::default())` for
ERE, or set `extended: false` for BRE. Use `find_at(record, offset)` for
successive matches. After an empty match advance one scalar or stop at
end of input. Split records at the caller's delimiter. For example, grep
with -z passes the bytes between NULs as a string with embedded newlines.
Set `newline` for line anchors and the REG_NEWLINE exclusions.
Set `sed: true` to reject malformed ERE intervals such as `a{1,x}`.
The default grep policy treats these as literal text. Both policies
parse `*?`, `+?` and `??` as stacked quantifiers with longest-match semantics.

`captures_at` ranks equal whole matches by group length in opening order.
`gnu_captures_at` uses branch order for sed substitutions. The alternatives
fixture demonstrates the difference. A group can be absent, empty or
nonempty. Byte ranges always refer to the original record.

The compiler and undo stack derive from Breenix's own libc regex. The
compiler accepts intervals through 32767, nesting through 128 groups and
up to 262144 instructions after expansion. The fixed bu-locale collation
has singleton equivalence classes. Case matching uses scalar mappings
without normalization or multi-character expansions.

Without references the search builds DFA transitions on demand. For a
fixed pattern the number of transitions computed is at most linear in
the record length, even when the cache fills. Capture requests and XBD
minimal repetitions replay the selected region with tagged states.
For back-references without unbounded repetition, the undo stack tries
starts in order and stops at the first successful start. With unbounded
repetition, a reverse automaton first allows each reference to
consume any string. It records possible starts and viable exits from
unrestricted dot-star loops. The undo stack verifies candidates in
leftmost order. Dense candidates can still require quadratic work.
Each filtered search scans the remaining record, even for an early match.
Reverse visits, verification instructions and individual reference
comparisons share the step budget. Exhaustion returns `Error::Limit`.

## Suite

The binary is a suite adapter only. To refresh the fixtures, make two
copies of the suite and keep the GNU cases for each oracle in its copy.
Set the manifest binary to `grep` for the -o cases or `sed` for the -E -n
substitutions. Run `bcapture --debian` on each directory, copy the output,
error and status files back unchanged and concatenate the ORACLE records.
The first line in edges.out ends in a matched space.

Behavior references include [POSIX XBD 9](https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/V1_chap09.html),
[regex(7)](https://man7.org/linux/man-pages/man7/regex.7.html),
[GNU grep chapter 3](https://www.gnu.org/software/grep/manual/grep.html#Regular-Expressions)
and [GNU sed chapter 5](https://www.gnu.org/software/sed/manual/sed.html#sed-regular-expressions).
