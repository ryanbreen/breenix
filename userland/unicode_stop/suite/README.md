The reference is a shell script, whose text was not read. It leaves a terminal
that is not a virtual console alone, and says so on standard output, where
unicode_start uses standard error. The captured cases show that for standard input
that is no terminal. The names of the terminals it takes and skips are host tests
in `crates/bu-keyboard/src/unicode.rs`.

On a console, observed as unicode_start's suite describes, it writes ESC % @, sets
the keyboard mode with kbd_mode -a, and clears iutf8. unicode_stop does the same.

The reference ignores --help and --version. Wonderland's own are host tests in
`tests/cli.rs`.
