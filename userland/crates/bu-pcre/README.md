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

The binary adapts suite input to this API. To refresh the GNU fixtures,
use bcapture on a suite copy with the manifest binary set to `grep`,
then copy back the golden directory including ORACLE.
