# bu-pcre

Compile once with `Regex::new` and call `find` per UTF-8 record. The result
is a half-open byte range, including the possibility of an empty match.
For repeated searches use `find_at` with a byte offset in the original
record to preserve lookbehind and anchors. Advance past a scalar after
an empty match. A caller must report `Error::Limit` as a matching error.

The grammar follows [pcre2pattern](https://www.pcre.org/current/doc/html/pcre2pattern.html)
and [pcre2syntax](https://www.pcre.org/current/doc/html/pcre2syntax.html)
for the grep subset. See [GNU grep programs](https://www.gnu.org/software/grep/manual/html_node/grep-Programs.html)
for digit handling. `\d` uses ASCII digits. POSIX digit and word categories
use the repository Unicode data. Regenerate the ranges with
`python3 generate.py` from this directory.

Each outer lookbehind alternative needs a known scalar width. Pattern
nesting is limited to 64 groups. The matcher counts work across candidate
starts, including failed paths and assertions. `search` accepts an explicit
step limit. There is also a ceiling on saved frames, choices and capture
history. Both limits return the same error. Only atomic groups (including
possessive repeats) and lookaround need nested matcher calls.

When all alternatives select the same mandatory literal with the same
case folding, the search rejects records missing it. For ordinary
backtracking, it skips starts too far from the first occurrence to
reach it, using the longest possible prefix across alternatives.
An unknown or unbounded prefix disables this skip. A single alternative
can also skip starts outside the leading character set.
A leading `.*` needs one attempt per line, or one per search in dotall
mode. Without backreferences, the matcher remembers up to 500,000
outer unbounded repeat states by loop and byte offset once the minimum
is met. This includes loops inside ordinary groups that run exactly
once.

For a single alternative starting with a bounded character repeat
with a positive minimum and maximum above one, the search slides a
window over each matching run. It tries the first window's exits in
greedy or lazy order. Each subsequent window adds only one possible
suffix position. The prefix leaves captures untouched, so a failed
suffix at the same position stays failed even with backreferences.
Other bounded repeats and loops inside repeated groups retain ordinary
backtracking.

The binary adapts suite input to this API. To refresh the GNU fixtures,
use bcapture on a suite copy with the manifest binary set to `grep`,
then copy back the golden directory including ORACLE.
