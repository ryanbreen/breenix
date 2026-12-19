//! Bounded productions for POSIX.1-2024 XCU chapter 2.
//! A ~digit hole takes a child of the appropriate grammar category.
//! Each alternative is a reduction, so delimiters stay paired.

#[derive(Clone)]
pub struct Form {
    text: &'static str,
    reductions: &'static [&'static str],
    children: Vec<Form>,
}

pub fn form(text: &'static str, reductions: &'static [&'static str], children: Vec<Form>) -> Form {
    Form {
        text,
        reductions,
        children,
    }
}

pub fn leaf(text: &'static str, reductions: &'static [&'static str]) -> Form {
    form(text, reductions, vec![])
}

impl Form {
    fn render(&self, out: &mut String) {
        let mut chars = self.text.chars();
        while let Some(c) = chars.next() {
            if c == '~' {
                let index = chars.next().unwrap().to_digit(10).unwrap();
                self.children[index as usize].render(out);
            } else {
                out.push(c);
            }
        }
    }

    pub fn script(&self) -> String {
        let mut out = String::new();
        self.render(&mut out);
        out.push('\n');
        out
    }

    pub fn candidates(&self) -> Vec<Form> {
        let mut result = Vec::new();
        for &text in self.reductions {
            let mut next = self.clone();
            next.text = text;
            result.push(next);
        }
        for (i, child) in self.children.iter().enumerate() {
            if self.text.contains(&format!("~{i}")) {
                for smaller in child.candidates() {
                    let mut next = self.clone();
                    next.children[i] = smaller;
                    result.push(next);
                }
            }
        }
        result
    }
}

struct Seed(u64);

impl Seed {
    // SplitMix64. A seed's choices do not depend on previous scripts.
    fn index(&mut self, count: u64) -> usize {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        ((z ^ (z >> 31)) % count) as usize
    }

    fn pick(&mut self, options: &[&'static str]) -> &'static str {
        options[self.index(options.len() as u64)]
    }

    fn value(&mut self) -> Form {
        leaf(
            self.pick(&[
                "''",
                "'a b'",
                "ababa",
                "'a::b:'",
                "' a : b '",
                "a",
                "23",
                "'$x'",
            ]),
            &["a", "''"],
        )
    }

    // 2.2, 2.5, and 2.6. Vary both word boundaries and the expansion
    // nested inside the word. Positional parameters can include null fields.
    fn word(&mut self) -> Form {
        let expansion = leaf(
            self.pick(&[
                "$x",
                "$@",
                "$*",
                "$1",
                "${#x}",
                "${x#a*}",
                "${x##*b}",
                "${x%a*}",
                "${x%%b*}",
                "${x#\"a\"*}",
                "${x:-$@}",
                "${x:+$*}",
                "${y:=$x}",
                "${y:-${x:-d}}",
                "${1+\"$@\"}",
                "$(printf '%s\\n' \"$x\")",
                "$(printf '\\377')",
                "$(printf '%s' \"$(printf %s \"$1\")\")",
                "`printf '%s\\n\\n' \"$x\"`",
                "`printf '\\377'`",
                "`printf %s \\`printf %s \"$1\"\\``",
                "$((2 + $#))",
            ]),
            &["a", "$x", "$1"],
        );
        form(
            self.pick(&[
                "~0",
                "\"~0\"",
                "p~0'q'",
                "\"p~0:$x\"",
                "\\$~0\"\"",
                "'a b'~0",
            ]),
            &["~0", "\"~0\""],
            vec![expansion],
        )
    }

    fn print(&mut self) -> Form {
        form(
            "printf '<%s>\\n' ~0",
            &["printf %s ~0", "printf x", ":"],
            vec![self.word()],
        )
    }

    fn number(&mut self) -> Form {
        leaf(
            self.pick(&["0", "1", "2", "7", "11", "19", "31", "64", "97", "123"]),
            &["0", "1"],
        )
    }

    // 2.6.4. Small, bounded operands, with assignment side effects visible.
    fn arithmetic(&mut self) -> Form {
        let expr = form(
            self.pick(&[
                "~0 ~1 ~2",
                "n=~0 ~1 ~2",
                "(~0 ~1 ~2) * 3",
                "~0 ? ~2 : 5",
                "~0 && (n=~2)",
                "(~0 ~1 ~2) || (n=3)",
            ]),
            &["~0", "~2", "~0 ~1 ~2"],
            vec![
                self.number(),
                leaf(
                    self.pick(&["+", "-", "*", "^", "==", "<", "&", "|"]),
                    &["+"],
                ),
                self.number(),
            ],
        );
        form(
            "printf '%s:%s\\n' \"$((~0))\" \"$n\"",
            &["printf %s $((~0))", ": $((~0))"],
            vec![expr],
        )
    }

    // 2.7.1-3 and 2.7.7. Read the file back so that append, truncation,
    // and an overwrite at the start give distinguishable output.
    fn file(&mut self) -> Form {
        form(
            "printf '%s\\n' ~0 >data\n~1\n~2",
            &["printf '%s\\n' ~0 >data\n~2", "printf x >data\n~1", "~1"],
            vec![
                self.value(),
                form(
                    self.pick(&[
                        "printf '%s\\n' ~0 >>data",
                        "printf '%s\\n' ~0 >data",
                        "(set -C; printf '%s\\n' ~0 >|data)",
                        "printf x 1<>data",
                    ]),
                    &[
                        "printf x >data",
                        "printf x 1<>data",
                        "printf x >>data",
                        "printf x >|data",
                    ],
                    vec![self.value()],
                ),
                form(
                    "while IFS= read -r v; do printf '<%s>' \"$v\"; done ~0",
                    &["read v ~0", "read v ~0\nprintf %s \"$v\""],
                    vec![leaf(self.pick(&["<data", "<>data"]), &["<data"])],
                ),
            ],
        )
    }

    // Keep the action and sender paired, including during reduction.
    fn signal_trap(&mut self) -> Form {
        form(
            "trap '~0' ~1\nkill -s ~1 \"$$\"\nprintf '%s:%s' \"$?\" \"$x\"",
            &["trap '~0' ~1\nkill -s ~1 \"$$\"", "trap '~0' ~1"],
            vec![
                leaf(
                    self.pick(&[
                        "printf %s \"$?\"",
                        "printf %s \"$x\" >&2",
                        "x=caught",
                        "exit 3",
                        "false",
                    ]),
                    &["printf x", ":"],
                ),
                leaf(self.pick(&["USR1", "USR2", "HUP", "TERM"]), &["HUP"]),
            ],
        )
    }

    fn command(&mut self, family: u64) -> Form {
        match family {
            0 => self.print(),
            1 => self.arithmetic(),
            // 2.7.4. Use read so no external utility consumes the document.
            2 => form(
                "IFS= read -r v ~0\n~1\nD\nprintf '%s\\n' \"$v\"",
                &["read v ~0\n~1\nD\nprintf %s \"$v\"", "read v ~0\n~1\nD"],
                vec![
                    leaf(self.pick(&["<<D", "<<'D'", "<<-D", "<<-\"D\""]), &["<<D"]),
                    leaf(
                        self.pick(&[
                            "\t$x",
                            "\t${x:-b}",
                            "\\$x $x",
                            "$((1+2))",
                            "$(printf %s \"$1\")",
                            "a\\\nb",
                            "\"$@\"",
                        ]),
                        &["x", "$x"],
                    ),
                ],
            ),
            3 if self.index(2) == 0 => self.file(),
            // 2.7.6. Left-to-right duplication and restoration.
            3 => form(
                "{ ~0; printf e >&2; } ~1\nprintf r",
                &["~0", "~0 ~1", "{ ~0; printf e >&2; } ~1"],
                vec![
                    self.print(),
                    leaf(
                        self.pick(&[
                            ">&2",
                            "2>&1",
                            "3>&1 1>&2 2>&3",
                            "2>&1 >/dev/null",
                            ">/dev/null 2>&1",
                            "3>&1 1>&3 3>&-",
                        ]),
                        &[">&2", "2>&1"],
                    ),
                ],
            ),
            // 2.15 trap. Vary the status entering the action and its destination.
            4 => form(
                "trap '~0' ~1\n~2\n~3",
                &["trap '~0' ~1\n~3", "trap '~0' ~1", "~2\n~3", "~2"],
                vec![
                    leaf(
                        self.pick(&[
                            "printf %s \"$?\"",
                            "printf %s \"$x\" >&2",
                            "printf %s \"$@\"",
                            "false",
                            "exit 3",
                        ]),
                        &["printf x", ":"],
                    ),
                    leaf(self.pick(&["0", "EXIT"]), &["0"]),
                    self.print(),
                    leaf(
                        self.pick(&["exit 7", "false", "(exit 4)", "trap - 0", "x=z", ":"]),
                        &[":"],
                    ),
                ],
            ),
            // 2.9.5. Assigned variables, positional parameters, and return.
            5 => form(
                "f() { ~0; ~1; }\n~2f ~3\nprintf '%s:%s:%s' \"$?\" \"$x\" \"$1\"",
                &[
                    "~0",
                    "f() { ~0; }\n~2f ~3",
                    "f() { ~0; ~1; }\n~2f ~3",
                    "f() { ~0; }\n~2f ~3\nprintf %s \"$x\"",
                ],
                vec![
                    self.print(),
                    leaf(
                        self.pick(&["return 5", "return", "x=r", "shift", "false"]),
                        &[":"],
                    ),
                    leaf(self.pick(&["", "x=z "]), &[""]),
                    self.value(),
                ],
            ),
            // 2.15 set -e, including the exceptions for tests and AND-OR lists.
            6 => form(
                "set -e\n~0\n~1",
                &["set -e\n~0", "~0\n~1", "~0"],
                vec![
                    form(
                        self.pick(&[
                            "~0",
                            "! ~0",
                            "~0 && :",
                            "~0 || :",
                            ": && ~0",
                            "~0 | :",
                            "if ~0; then :; fi",
                            "while ~0; do break; done",
                            "until ~0; do break; done",
                            "{ ~0 && :; }",
                            "( ~0 && : )",
                            "f() { ~0; printf f; }\nf || :",
                            "printf %s \"$( ~0; printf s)\"",
                            "v=$( ~0; printf s)",
                        ]),
                        &["~0"],
                        vec![leaf(
                            self.pick(&["false", "(exit 5)", "{ false; false; }"]),
                            &["false"],
                        )],
                    ),
                    self.print(),
                ],
            ),
            // 2.9.2. Only the reader writes to inherited stdout.
            7 => form(
                "~0printf '%s\\n' ~1 | { read -r v; ~2; }\nprintf %s \"$?\"",
                &[
                    "printf '%s\\n' ~1 | read v",
                    "~0printf '%s\\n' ~1 | { read -r v; ~2; }",
                ],
                vec![
                    leaf(self.pick(&["", "! "]), &[""]),
                    self.value(),
                    leaf(
                        self.pick(&[
                            "printf %s \"$v\"",
                            "false",
                            "exit 4",
                            "printf %s \"$?\" >&2",
                        ]),
                        &[":"],
                    ),
                ],
            ),
            // 2.9.4. Compound commands and pattern matching (2.14).
            8 => form(
                "( x=~0; ~1; ~2 )\nprintf '%s:%s' \"$?\" \"$x\"",
                &["~1", "( ~1 )", "( x=~0; ~1 )", "( x=~0 )\nprintf %s \"$x\""],
                vec![
                    self.value(),
                    self.print(),
                    leaf(self.pick(&["exit 6", "false", ":"]), &[":"]),
                ],
            ),
            9 => form(
                "case \"$x\" in ~0) ~1;; *) printf n;; esac",
                &["~1", "case $x in ~0) ~1;; esac"],
                vec![
                    leaf(
                        self.pick(&[
                            "a*", "?b*", "''|a", "[!a]*", "\"$1\"", "a\\*|*b", "${1:-x}*",
                        ]),
                        &["*"],
                    ),
                    self.print(),
                ],
            ),
            10 => form(
                "for x ~0do ~1; ~2; done",
                &["~1", "for x ~0do ~1; done"],
                vec![
                    leaf(
                        self.pick(&["", "in a b; ", "in \"$@\"; ", "in $x; "]),
                        &[""],
                    ),
                    self.print(),
                    leaf(self.pick(&["break", "continue", "false", ":"]), &[":"]),
                ],
            ),
            _ => form(
                "~0; do ~1; break; done",
                &["~1"],
                vec![
                    leaf(
                        self.pick(&[
                            "while :",
                            "until false",
                            "while false",
                            "until :",
                            "while test -n \"$x\"",
                        ]),
                        &["while :"],
                    ),
                    self.print(),
                ],
            ),
        }
    }
}

pub fn generate(seed: u64) -> Form {
    let mut rng = Seed(seed);
    let signal = seed % 12 == 4 && rng.index(2) == 0;
    let mut cmd = if signal {
        rng.signal_trap()
    } else {
        rng.command(seed % 12)
    };
    // Newlines around a list keep a here-document terminator on its own line.
    for _ in 0..rng.index(3) {
        cmd = form(
            rng.pick(&[
                // 2.5.2: $$ still names the outer shell in a subshell.
                if signal { "{\n~0\n}" } else { "(\n~0\n)" },
                "{\n~0\n} >&2",
                "if :; then\n~0\nfi",
                "set -e\n~0",
                "trap 'printf %s \"$?\"' EXIT\n~0",
                "fuzz() {\n~0\n}\nfuzz \"$@\"",
                "for y in a b; do\n~0\ndone",
                "{\n~0\n} || printf e",
            ]),
            &["~0"],
            vec![cmd],
        );
    }
    form(
        "~0~1~2~3",
        &["~3", "~0~3", "~1~3", "~2~3"],
        vec![
            form("x=~0\n", &[""], vec![rng.value()]),
            leaf(rng.pick(&["", "IFS=:\n", "IFS=' :'\n", "IFS=\n"]), &[""]),
            form(
                "set -- ~0 ~1\n",
                &["", "set -- ~0\n", "set -- ~1\n"],
                vec![rng.value(), rng.value()],
            ),
            cmd,
        ],
    )
}
