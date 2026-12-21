//! Match the suite's native argv against the release inventory, before
//! formatting anything for JSON. Publish only names from the inventory.
use bu_case::{json::Json, Case, Stdout, Step};
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::ffi::OsStrExt;

#[derive(Clone, Copy)]
struct OptionName {
    name: &'static str,
    required: bool,
    optional: bool,
}

const INVENTORY: &str = include_str!("../options.tsv");

/// A reviewed case and its exact arguments.
struct Witness {
    name: &'static str,
    case: &'static str,
    argv: Vec<&'static str>,
}

/// hostname(1) answers one query. A later query replaces an earlier one.
fn credit(program: &str, found: &mut BTreeSet<&'static str>, name: &'static str) {
    const QUERIES: [&str; 7] = ["-s", "-f", "-d", "-a", "-i", "-I", "-A"];
    if matches!(program, "hostname" | "dnsdomainname") && QUERIES.contains(&name) {
        found.retain(|n| !QUERIES.contains(n));
    }
    found.insert(name);
}

impl Witness {
    fn parse(mut fields: std::str::Split<'static, char>) -> Option<Self> {
        Some(Self {
            name: fields.next()?,
            case: fields.next()?,
            argv: fields.collect(),
        })
    }
    fn proves(&self, case: &Case) -> bool {
        case.id == self.case
            && case
                .argv
                .iter()
                .map(|a| a.as_bytes())
                .eq(self.argv.iter().map(|a| a.as_bytes()))
    }
}

pub struct Inventory {
    mode: Option<Witness>,
    failures: Vec<Witness>,
    daily: BTreeSet<&'static str>,
    forms: Vec<&'static str>,
    spellings: BTreeMap<&'static [u8], OptionName>,
}

impl Inventory {
    pub fn load(program: &str) -> Option<Self> {
        Self::load_with(program, "")
    }

    /// The program's row and witnesses from `extra`, the rows a host repository
    /// keeps for commands of its own (--option-map --extra-rows), then from the
    /// built-in inventory.
    pub fn load_with(program: &str, extra: &'static str) -> Option<Self> {
        let lines = || extra.lines().chain(INVENTORY.lines());
        let mut row = lines().map(|s| s.split('\t')).find(|r| {
            r.clone()
                .next()
                .is_some_and(|names| names.split(',').any(|n| n == program))
        })?;
        let mut daily: BTreeSet<_> = row.nth(1)?.split_ascii_whitespace().collect();
        let mode = lines().find_map(|line| {
            let mut fields = line.strip_prefix("#alias\t")?.split('\t');
            if fields.next()? != program {
                return None;
            }
            fields.next()?;
            let mode = Witness::parse(fields)?;
            daily.insert(mode.name);
            Some(mode)
        });
        let failures = lines()
            .filter_map(|line| {
                let mut fields = line.strip_prefix("#witness\t")?.split('\t');
                (fields.next()? == program).then(|| Witness::parse(fields))?
            })
            .collect();
        let mut forms = Vec::new();
        let mut spellings = BTreeMap::new();
        for group in row.next()?.split_ascii_whitespace() {
            if group.starts_with('@') {
                forms.push(group);
                continue;
            }
            let name = group.split(',').next()?.trim_end_matches([':', '?']);
            for token in group.split(',') {
                // A lone colon is expr's infix match operator.
                let spelling = if token == ":" {
                    token
                } else {
                    token.trim_end_matches([':', '?'])
                };
                let option = OptionName {
                    name,
                    required: token != spelling && token.ends_with(':'),
                    optional: token.ends_with('?'),
                };
                spellings.insert(spelling.as_bytes(), option);
            }
        }
        Some(Self {
            mode,
            failures,
            daily,
            forms,
            spellings,
        })
    }

    fn matches(&self, program: &str, case: &Case) -> BTreeSet<&'static str> {
        let mut found = BTreeSet::new();
        // A successful override cannot demonstrate what the name selects.
        if let Some(mode) = &self.mode {
            if mode.proves(case) {
                found.insert(mode.name);
            }
        }
        // Match complete reviewed input sequences, never snippets that might
        // be inserted text, a search pattern, or an unsubmitted command.
        if matches!(program, "vi" | "ex" | "view") {
            if let Some(script) = &case.script {
                let keys: Vec<u8> = script
                    .steps
                    .iter()
                    .filter_map(|step| match step {
                        Step::Send(bytes) => Some(bytes.as_slice()),
                        _ => None,
                    })
                    .flatten()
                    .copied()
                    .collect();
                match keys.as_slice() {
                    b"iHi \x1bA!\x1boextra\x1bu\x12:%s/one/ONE/g\r:w\r:e!\r:set nu\r:q\r" => {
                        found.extend(["@editing", "@substitution", "@write-quit"])
                    }
                    b"/one\rnveclast\x1bVjdGpoend\x1b:w\r:set nu\r:q\r" => {
                        found.extend(["@editing", "@visual", "@write-quit"])
                    }
                    b"a!\x1b:wq\r" => found.extend(["@editing", "@write-quit"]),
                    b":s/o/X/\rj&:q!\r" => found.extend(["@editing", "@substitution"]),
                    _ => {}
                }
            }
        }
        if matches!(program, "dig" | "host") {
            for word in &case.argv {
                match word.as_bytes() {
                    b"+short" => {
                        found.insert("+short");
                    }
                    b"+trace" => {
                        found.insert("+trace");
                    }
                    _ => {}
                }
            }
        }
        if program == "nslookup"
            && case
                .argv
                .iter()
                .any(|s| s.as_bytes().starts_with(b"-type="))
        {
            found.insert("-type");
        }
        if program == "telnet" && case.argv.len() == 2 {
            found.insert("@host-port");
            if case.script.as_ref().is_some_and(|script| {
                script
                    .steps
                    .iter()
                    .any(|s| matches!(s,Step::Send(b) if b==&[29]))
            }) {
                found.insert("@escape");
            }
        }
        let first = case.argv.first().map(|s| s.as_bytes()).unwrap_or_default();
        let plain = !first.starts_with(b"-") || first == b"-";
        for &form in &self.forms {
            let matched = match form {
                "@level" => {
                    case.argv.len() == 1
                        && matches!(first, [b'0'..=b'6' | b's' | b'S' | b'q' | b'Q'])
                }
                "@no-args" => case.argv.is_empty(),
                "@pid" if program == "pslog" => {
                    !case.argv.is_empty()
                        && case.argv.iter().all(|s| {
                            !s.is_empty() && s.as_bytes().iter().all(u8::is_ascii_digit)
                        })
                }
                // pwdx(1) takes PIDs. A fixture PID is one too.
                "@pid" if program == "pwdx" => {
                    !case.argv.is_empty()
                        && case.argv.iter().all(|s| {
                            s == "{pid}"
                                || !s.is_empty() && s.as_bytes().iter().all(u8::is_ascii_digit)
                        })
                }
                // ps(1) BSD syntax: a selects other users' processes, x adds
                // those without a terminal, and u adds the user column.
                "@aux" if program == "ps" => first == b"aux",
                "@sar-options" if program == "sadf" => case
                    .argv
                    .windows(2)
                    .any(|pair| pair[0] == "--" && pair[1].as_bytes().starts_with(b"-")),
                "@source-dest" => plain && case.argv.len() == 2,
                "@file" | "@terminal" => plain && case.argv.len() == 1,
                "@user" => plain && !case.argv.is_empty(),
                "@input" => plain,
                "@export" => {
                    program == "blkid"
                        && case.argv.windows(2).any(|pair| {
                            (pair[0] == "-o" || pair[0] == "--output") && pair[1] == "export"
                        })
                }
                "@strings" => plain && !case.argv.is_empty(),
                // The terminal diagnostic does not show what was written, so
                // the case must also compare the file and its contents.
                "@nohup.out" => {
                    plain
                        && !case.argv.is_empty()
                        && case.env.contains_key("BTEST_TERMINAL")
                        && case.tree.contains_key(std::path::Path::new("nohup.out"))
                }
                "@script" => program == "dc" && plain,
                "@format" => program == "printf" && plain && !case.argv.is_empty(),
                "@command" | "@duration" => plain && !case.argv.is_empty(),
                "@+line" => {
                    first.starts_with(b"+")
                        && first.len() > 1
                        && first[1..].iter().all(u8::is_ascii_digit)
                }
                "@+/pattern" => first.starts_with(b"+/") && first.len() > 2,
                // groupdel's and newgrp's group name is the last word.
                "@group" if matches!(program, "groupdel" | "newgrp") => case
                    .argv
                    .last()
                    .is_some_and(|a| !a.as_bytes().starts_with(b"-")),
                // ifconfig(8): an interface alone shows it; after it, up,
                // down, or an address with its netmask configure it.
                "@iface" if program == "ifconfig" => plain && case.argv.len() == 1,
                "@up" | "@down" if program == "ifconfig" => {
                    plain && case.argv.len() > 1 && case.argv[1..].iter().any(|w| w == &form[1..])
                }
                "@address-netmask" if program == "ifconfig" => {
                    plain && case.argv.len() == 4 && case.argv[2] == "netmask"
                }
                // ss(8): a state filter names a state or a group after state.
                "@state" if program == "ss" => case
                    .argv
                    .iter()
                    .position(|w| w == "state")
                    .is_some_and(|i| i + 1 < case.argv.len()),
                _ => false,
            };
            if matched {
                found.insert(form);
            }
        }
        // Alone, -h asks for help. Elsewhere it takes a host.
        if program == "sudo" && case.argv == ["-h"] {
            found.insert("--help");
            return found;
        }
        let posix = case.env.contains_key("POSIXLY_CORRECT");
        if matches!(program, "true" | "false") && (posix || case.argv.len() != 1) {
            return found;
        }
        // These print their own text and return before any query.
        if program == "hostname"
            && case
                .argv
                .iter()
                .any(|a| matches!(a.to_str(), Some("-V" | "--version" | "-h" | "--help")))
        {
            return found;
        }
        let echo = program == "echo";
        if echo && posix && case.argv.first().is_none_or(|s| s != "-n") {
            return found;
        }
        // Do not credit flags passed to a child command.
        let stop_at_operand = posix
            || matches!(
                program,
                "echo"
                    | "env"
                    | "nice"
                    | "nohup"
                    | "timeout"
                    | "setsid"
                    | "flock"
                    | "time"
                    | "xargs"
                    | "watch"
                    | "chroot"
                    | "getopt"
                    | "psh"
            );
        let mut operand = None;
        let mut args = case.argv.iter().map(|s| s.as_bytes());
        while let Some(original) = args.next() {
            let word = original;
            // ar accepts its operation and modifiers with or without a dash.
            let operation;
            let word = if program == "ar"
                && args.len() + 1 == case.argv.len()
                && !word.starts_with(b"-")
            {
                operation = [b"-".as_slice(), word].concat();
                operation.as_slice()
            } else {
                word
            };
            if word == b"--" {
                if operand.is_none() {
                    operand = args.next().map(|arg| (arg, args.len()));
                }
                break;
            }
            // The fixture root selects input data and is outside the tag inventory.
            if program == "findfs" && word == b"--sysroot" {
                args.next();
                continue;
            }
            if program == "find" && matches!(word, b"-exec" | b"-execdir" | b"-ok" | b"-okdir") {
                if let Some(option) = self.spellings.get(word) {
                    found.insert(option.name);
                }
                args.find(|arg| matches!(*arg, b";" | b"+"));
                continue;
            }
            // Match only option words, after -- and required values have
            // been handled. A modern -n -2 must not prove head -2.
            let first_word = args.len() + 1 == case.argv.len();
            let version = case.env.get("_POSIX2_VERSION").and_then(|v| v.to_str());
            let traditional = matches!(version, Some("199209" | "200809"));
            for &form in &self.forms {
                let decimal = |s: &[u8]| !s.is_empty() && s.iter().all(u8::is_ascii_digit);
                let tail_count = |n: &[u8]| {
                    let digits = n.iter().take_while(|b| b.is_ascii_digit()).count();
                    first_word
                        && case.argv.len() <= 2
                        && digits != 0
                        && matches!(
                            &n[digits..],
                            b"" | b"f" | b"b" | b"c" | b"l" | b"bf" | b"cf" | b"lf"
                        )
                };
                let matched = match (form, word) {
                    ("@-NUM", [b'-', n @ ..]) => match program {
                        "expand" | "unexpand" => n.split(|&b| b == b',').all(decimal),
                        "head" => {
                            let digits = n.iter().take_while(|b| b.is_ascii_digit()).count();
                            first_word
                                && digits != 0
                                && n[digits..].iter().all(|b| b"bkmlcqv".contains(b))
                        }
                        "tail" => tail_count(n),
                        _ => decimal(n),
                    },
                    ("@+NUM", [b'+', n @ ..]) => match program {
                        "tail" => tail_count(n) && version != Some("200112"),
                        "uniq" => decimal(n) && traditional && operand.is_none(),
                        _ => false,
                    },
                    ("@+POS", [b'+', n @ ..]) => {
                        decimal(n)
                            && (traditional
                                || (!posix
                                    && args.clone().next().is_some_and(|s| {
                                        s.strip_prefix(b"-").is_some_and(decimal)
                                    })))
                    }
                    ("@+OFFSET", [b'+', n @ ..]) => first_word && args.len() == 0 && decimal(n),
                    ("@MMDDhhmmYY", n) => {
                        first_word
                            && args.len() > 0
                            && version == Some("199209")
                            && n.len() == 10
                            && decimal(n)
                    }
                    _ => false,
                };
                if matched {
                    found.insert(form);
                }
            }
            let numeric_signal = program == "kill"
                && args.len() + 1 == case.argv.len()
                && word.starts_with(b"-")
                && word.len() > 1
                && word[1..].iter().all(u8::is_ascii_digit);
            let key = if program == "find" && word.starts_with(b"-newer") && word.len() == 8 {
                b"-newerXY".as_slice()
            } else if numeric_signal {
                b"-s".as_slice()
            } else if word.starts_with(b"--") || program == "dd" {
                word.split(|&b| b == b'=').next().unwrap()
            } else {
                word
            };
            if let Some(option) = self.spellings.get(key) {
                credit(program, &mut found, option.name);
                if option.required && !numeric_signal && !word.contains(&b'=') {
                    args.next();
                }
                continue;
            }
            // A plus sign turns a setting off, and more options can follow.
            if program == "psh" && word.len() > 1 && word.starts_with(b"+") {
                continue;
            }
            if !word.starts_with(b"-") || word == b"-" {
                operand.get_or_insert((original, args.len()));
                if stop_at_operand || program == "sed" {
                    break;
                }
                continue;
            }
            // An invalid echo cluster and the rest of its argv are literal.
            if echo && !word[1..].iter().all(|b| b"neE".contains(b)) {
                break;
            }
            if word.starts_with(b"--")
                || matches!(program, "test" | "bracket" | "find")
                || program == "stty" && !word[1..].iter().all(|b| b"agF".contains(b))
            {
                continue;
            }
            for (index, &flag) in word.iter().enumerate().skip(1) {
                if program == "psh" && flag == b'o' {
                    // POSIX sh(1p): the next argument names the setting.
                    let name = args.next().unwrap_or_default();
                    let form = |f: &&&str| f.as_bytes()[1..] == *name;
                    found.extend(self.forms.iter().find(form));
                    continue;
                }
                let Some(option) = self.spellings.get([b'-', flag].as_slice()) else {
                    break;
                };
                credit(program, &mut found, option.name);
                if option.required || option.optional {
                    if option.required && index + 1 == word.len() {
                        args.next();
                    }
                    break;
                }
            }
        }
        // Values consumed by switches are never operands. A reference file
        // replaces the mode, owner, or group, leaving only target paths.
        if let Some((word, remaining)) = operand {
            // Inspect the positional script only. A file name following -f
            // or -e is not a script, even if it looks like one.
            if program == "sed" && !found.contains("-e") && !found.contains("-f") {
                let address = word.iter().take_while(|b| b.is_ascii_digit()).count();
                let command = word.get(address).copied();
                if address > 0 && command.is_some_and(|c| !c.is_ascii_whitespace()) {
                    found.insert("@addresses");
                }
                if command.is_some_and(|c| b"acdiFpsyz".contains(&c)) {
                    found.insert("@script-commands");
                }
            }
            let explicit = remaining > 0 && !found.contains("--reference");
            for &form in &self.forms {
                let matched = match form {
                    "@tag" if program == "findfs" => [b"UUID=", b"LABEL=" as &[u8]]
                        .iter()
                        .any(|tag| word.strip_prefix(*tag).is_some_and(|s| !s.is_empty())),
                    "@format" if program == "date" => word.starts_with(b"+"),
                    "@script" if program == "sed" => !found.contains("-e") && !found.contains("-f"),
                    "@fd" => {
                        remaining == 0 && !word.is_empty() && word.iter().all(u8::is_ascii_digit)
                    }
                    "@octal" => {
                        explicit
                            && !word.is_empty()
                            && word.iter().all(|b| matches!(b, b'0'..=b'7'))
                    }
                    "@symbolic" => explicit && word.iter().any(|b| matches!(b, b'+' | b'-' | b'=')),
                    "@group" => explicit,
                    "@user:group" => {
                        explicit
                            && word
                                .iter()
                                .position(|&b| b == b':')
                                .is_some_and(|i| i > 0 && i + 1 < word.len())
                    }
                    // The console commands' operands: a terminal number (or
                    // the fixture's spare terminal), a device, a keymap, a
                    // font, a display mode, and scan code and key code pairs.
                    // @vt and @device follow whichever row declares them,
                    // a host repository's own rows included.
                    "@vt" => {
                        word == b"{other}"
                            || !word.is_empty() && word.iter().all(u8::is_ascii_digit)
                    }
                    "@device" => true,
                    "@map" if program == "loadkeys" => true,
                    "@font" if program == "setfont" => true,
                    "@mode" if program == "fbset" => true,
                    "@scancode-keycode" if program == "setkeycodes" => {
                        let tail = &case.argv[case.argv.len() - remaining..];
                        remaining % 2 == 1 && tail.iter().all(|w| !w.as_bytes().starts_with(b"-"))
                    }
                    _ => false,
                };
                if matched {
                    found.insert(form);
                }
            }
        }
        if program == "psh" {
            // psh remembers commands without -h too, so only the case that
            // starts with +h shows its effect. The others change only what a
            // terminal shows.
            found.retain(|name| match *name {
                "-h" => case.id == "hash-option",
                "-b" | "@nolog" | "@vi" => case.script.is_some(),
                _ => true,
            });
            // Match complete reviewed scripts.
            found.extend(match (case.id.as_str(), operand) {
                ("trap-option", Some((b"trap 'echo bye $?' EXIT; (exit 3); true", 0))) => {
                    Some("@trap")
                }
                ("jobs-option", Some((script, 0)))
                    if script.starts_with(b"f() { (kill -STOP 0; echo resumed; exit 4);")
                        && found.contains("-m") =>
                {
                    Some("@job-control")
                }
                ("conditional-option", Some((script, 0)))
                    if script.starts_with(b"[[ abc == a?(b)* && ! abc =~ ^b && (") =>
                {
                    Some("@conditional")
                }
                _ => None,
            });
        }
        // Record-only requests never reach the supervisor. A successful
        // no-action run cannot distinguish the feeder from a fork parent.
        if matches!(program, "halt" | "poweroff" | "reboot") && found.contains("-w") {
            found.remove("-f");
            found.remove("-p");
        }
        if program == "watchdog" && case.id == "noact" {
            found.remove("-F");
        }
        found
    }

    pub fn record(
        &self,
        suite: &std::path::Path,
        program: &str,
        cases: &[Case],
        passed: Option<&BTreeSet<&str>>,
        answered: &BTreeSet<&str>,
    ) -> std::io::Result<Json> {
        let mut covered = BTreeSet::new();
        let mut by_case = BTreeMap::new();
        for case in cases {
            // A correct diagnostic can pass comparison before any flag takes effect.
            // Status 1 also represents an ordinary difference or false predicate.
            let status =
                std::fs::read_to_string(suite.join("golden").join(format!("{}.status", case.id)))?;
            // timeout(1) exits 124 at the limit and 137 after KILL. watch(1)
            // exits 8 when -e stops it. Their usage errors exit 125 and 1.
            let exercised = status.trim() == "0"
                || answered.contains(case.id.as_str())
                || program == "timeout" && matches!(status.trim(), "124" | "137")
                || program == "watch" && status.trim() == "8"
                // openvt's probe exits 23 only after it reads the keys
                // injected into the foreground terminal, which -s selected.
                || program == "openvt" && case.id == "switch-wait" && status.trim() == "23"
                || program == "yes"
                    && status.trim() == "signal:13"
                    && matches!(case.stdout, Stdout::Prefix(_))
                // These refusals happen only because of the option.
                || matches!(
                    (program, case.id.as_str()),
                    ("comm", "strict") | ("patch", "forward")
                )
                || status.trim() == "1"
                    && matches!(
                        program,
                        "false"
                            | "expr"
                            | "cmp"
                            | "diff"
                            | "diff3"
                            | "sdiff"
                            | "zcmp"
                            | "zdiff"
                            | "test"
                            | "bracket"
                            | "grep"
                            | "egrep"
                            | "fgrep"
                            | "zgrep"
                            | "zegrep"
                            | "zfgrep"
                    );
            let names = if exercised {
                self.matches(program, case)
            } else {
                // Credit one named option, not the rest of the arguments.
                self.failures
                    .iter()
                    .filter(|w| w.proves(case))
                    .map(|w| w.name)
                    .collect()
            };
            if passed.is_some_and(|ids| ids.contains(case.id.as_str())) {
                covered.extend(names.iter().copied());
            }
            by_case.insert(
                case.id.clone(),
                Json::Array(names.into_iter().map(Json::from).collect()),
            );
        }
        if passed.is_none() {
            return Ok(Json::Object(by_case));
        }
        Ok(Json::object([
            (
                "daily",
                Json::Array(
                    covered
                        .intersection(&self.daily)
                        .copied()
                        .map(Json::from)
                        .collect(),
                ),
            ),
            (
                "full",
                Json::Array(covered.into_iter().map(Json::from).collect()),
            ),
            ("by_case", Json::Object(by_case)),
        ]))
    }
}
