use super::*;
use compression::Form;
use parts::Change;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Args {
    cmd: &'static str,
    opts: BTreeMap<&'static str, Vec<Vec<u8>>>,
    pub files: Vec<Vec<u8>>,
    /// The last of --compress-debug-sections and --decompress-debug-sections.
    pub compress: Option<Form>,
    /// Report a --change-section option that names no section.
    pub warnings: bool,
    /// The last of --enable- and --disable-deterministic-archives.
    pub deterministic: bool,
    /// The last change to the start address.
    pub start: Option<Change>,
}
use bu_opt::{Arg, Spec};
fn header_specs() -> Vec<Spec> {
    vec![
        Spec::new("input-mach", None, Arg::Required),
        Spec::new("input-type", None, Arg::Required),
        Spec::new("input-osabi", None, Arg::Required),
        Spec::new("input-abiversion", None, Arg::Required),
        Spec::new("output-mach", None, Arg::Required),
        Spec::new("output-type", None, Arg::Required),
        Spec::new("output-osabi", None, Arg::Required),
        Spec::new("output-abiversion", None, Arg::Required),
        Spec::new("enable-x86-feature", None, Arg::Required),
        Spec::new("disable-x86-feature", None, Arg::Required),
        Spec::new("version", Some('v'), Arg::Flag),
        Spec::new("help", Some('h'), Arg::Flag),
    ]
}
fn shared() -> Vec<Spec> {
    vec![
        Spec::new("target", Some('F'), Arg::Required),
        Spec::new("input-target", Some('I'), Arg::Required),
        Spec::new("output-target", Some('O'), Arg::Required),
        Spec::new("strip-unneeded", None, Arg::Flag),
        Spec::new("keep-symbol", Some('K'), Arg::Required),
        Spec::new("keep-file-symbols", None, Arg::Flag),
        Spec::new("keep-section-symbols", None, Arg::Flag),
        Spec::new("strip-symbol", Some('N'), Arg::Required),
        Spec::new("wildcard", Some('w'), Arg::Flag),
        Spec::new("discard-all", Some('x'), Arg::Flag),
        Spec::new("discard-locals", Some('X'), Arg::Flag),
        Spec::new("remove-section", Some('R'), Arg::Required),
        Spec::new("keep-section", None, Arg::Required),
        Spec::new("remove-relocations", None, Arg::Required),
        Spec::new("strip-section-headers", None, Arg::Flag),
        Spec::new("preserve-dates", Some('p'), Arg::Flag),
        Spec::new("only-keep-debug", None, Arg::Flag),
        Spec::new("strip-dwo", None, Arg::Flag),
        Spec::new("verbose", Some('v'), Arg::Flag),
        Spec::new("version", Some('V'), Arg::Flag),
        Spec::new("help", Some('h'), Arg::Flag),
        Spec::new("info", None, Arg::Flag),
        Spec::new("enable-deterministic-archives", Some('D'), Arg::Flag),
        Spec::new("disable-deterministic-archives", Some('U'), Arg::Flag),
        Spec::new("merge-notes", Some('M'), Arg::Flag),
        Spec::new("no-merge-notes", None, Arg::Flag),
    ]
}
fn copy() -> Vec<Spec> {
    vec![
        Spec::new("strip-all", Some('S'), Arg::Flag),
        Spec::new("strip-debug", Some('g'), Arg::Flag),
        Spec::new("only-section", Some('j'), Arg::Required),
        Spec::new("strip-unneeded-symbol", None, Arg::Required),
        Spec::new("keep-global-symbol", Some('G'), Arg::Required),
        Spec::new("localize-hidden", None, Arg::Flag),
        Spec::new("localize-symbol", Some('L'), Arg::Required),
        Spec::new("globalize-symbol", None, Arg::Required),
        Spec::new("weaken-symbol", Some('W'), Arg::Required),
        Spec::new("weaken", None, Arg::Flag),
        Spec::new("add-section", None, Arg::Required),
        Spec::new("dump-section", None, Arg::Required),
        Spec::new("update-section", None, Arg::Required),
        Spec::new("rename-section", None, Arg::Required),
        Spec::new("prefix-sections", None, Arg::Required),
        Spec::new("prefix-alloc-sections", None, Arg::Required),
        Spec::new("prefix-symbols", None, Arg::Required),
        Spec::new("redefine-sym", None, Arg::Required),
        Spec::new("add-gnu-debuglink", None, Arg::Required),
        Spec::new("gap-fill", None, Arg::Required),
        Spec::new("pad-to", None, Arg::Required),
        Spec::new("set-start", None, Arg::Required),
        Spec::new("adjust-start", None, Arg::Required),
        Spec::new("change-start", None, Arg::Required),
        Spec::new("change-addresses", None, Arg::Required),
        Spec::new("adjust-vma", None, Arg::Required),
        Spec::new("change-section-address", None, Arg::Required),
        Spec::new("adjust-section-vma", None, Arg::Required),
        Spec::new("change-section-lma", None, Arg::Required),
        Spec::new("change-section-vma", None, Arg::Required),
        Spec::new("change-warnings", None, Arg::Flag),
        Spec::new("adjust-warnings", None, Arg::Flag),
        Spec::new("no-change-warnings", None, Arg::Flag),
        Spec::new("no-adjust-warnings", None, Arg::Flag),
        Spec::new("add-symbol", None, Arg::Required),
        Spec::new("compress-debug-sections", None, Arg::Optional),
        Spec::new("decompress-debug-sections", None, Arg::Flag),
        Spec::new("elf-stt-common", None, Arg::Required),
        Spec::new("change-leading-char", None, Arg::Flag),
        Spec::new("alt-machine-code", None, Arg::Required),
        Spec::new("set-section-alignment", None, Arg::Required),
        Spec::new("set-section-flags", None, Arg::Required),
        Spec::new("reverse-bytes", None, Arg::Required),
        Spec::new("extract-dwo", None, Arg::Flag),
        Spec::new("extract-symbol", None, Arg::Flag),
        Spec::new("binary-architecture", Some('B'), Arg::Required),
        Spec::new("binary-symbol-prefix", None, Arg::Required),
        Spec::new("interleave", None, Arg::Optional),
        Spec::short_value("interleave", 'i'),
        Spec::new("interleave-width", None, Arg::Required),
        Spec::new("byte", Some('b'), Arg::Required),
        Spec::new("keep-symbols", None, Arg::Required),
        Spec::new("strip-symbols", None, Arg::Required),
        Spec::new("strip-unneeded-symbols", None, Arg::Required),
        Spec::new("keep-global-symbols", None, Arg::Required),
        Spec::new("localize-symbols", None, Arg::Required),
        Spec::new("globalize-symbols", None, Arg::Required),
        Spec::new("weaken-symbols", None, Arg::Required),
        Spec::new("redefine-syms", None, Arg::Required),
        Spec::new("remove-leading-char", None, Arg::Flag),
    ]
}
fn strip() -> Vec<Spec> {
    vec![
        Spec::new("strip-all", Some('s'), Arg::Flag),
        Spec::new("strip-debug", Some('S'), Arg::Flag),
        Spec::short_only("strip-debug", 'g'),
        Spec::short_only("strip-debug", 'd'),
        Spec::short_value("output", 'o'),
    ]
}

impl Args {
    pub fn parse(cmd: &str, argv: impl Iterator<Item = OsString>) -> Result<Self> {
        let mut table = if cmd == "elfedit" {
            header_specs()
        } else {
            shared()
        };
        match cmd {
            "strip" => table.extend(strip()),
            "objcopy" => table.extend(copy()),
            _ => {}
        }
        let mut args = Self {
            cmd: match cmd {
                "strip" => "strip",
                "objcopy" => "objcopy",
                _ => "elfedit",
            },
            warnings: true,
            deterministic: true,
            ..Self::default()
        };
        let mut words = Vec::new();
        for word in argv {
            crate::cli::expand(word.into_vec(), 0, &mut words)?;
        }
        let words = words
            .into_iter()
            .map(OsString::from_vec)
            .collect::<Vec<_>>();
        let parsed = bu_opt::getopt_native(&table, &words).map_err(|e| {
            let _ = std::io::stderr()
                .lock()
                .write_all(&[cmd.as_bytes(), b": ", e.as_bytes(), b"\n"].concat());
            bad("")
        })?;
        args.files = parsed
            .operands
            .into_iter()
            .map(|v| v.as_bytes().to_vec())
            .collect();
        for opt in parsed.options {
            let key = match opt.name {
                "adjust-vma" => "change-addresses",
                "adjust-section-vma" => "change-section-address",
                name => name,
            };
            let value = opt.value.map(OsStrExt::as_bytes).unwrap_or_default();
            args.check(opt.name, value)?;
            match key {
                "adjust-start" | "change-start" | "change-addresses" => {
                    args.start = Some(Change::delta(value)?)
                }
                "change-warnings" | "adjust-warnings" => args.warnings = true,
                "no-change-warnings" | "no-adjust-warnings" => args.warnings = false,
                "enable-deterministic-archives" => args.deterministic = true,
                "disable-deterministic-archives" => args.deterministic = false,
                "decompress-debug-sections" => args.compress = Some(Form::None),
                "compress-debug-sections" => {
                    args.compress = Some(Form::parse(value).ok_or_else(|| {
                        args.report(
                            &[
                                b"unrecognized --compress-debug-sections type `",
                                value,
                                b"'",
                            ]
                            .concat(),
                        )
                    })?)
                }
                "alt-machine-code" => match number(value) {
                    Ok(n @ 1..=0xffff) => {
                        let text =
                            format!("this target does not support {n} alternative machine codes");
                        args.report(text.as_bytes());
                        args.report(b"treating that number as an absolute e_machine value instead");
                    }
                    _ => return Err(args.report(b"unable to parse alternative machine code")),
                },
                "elf-stt-common" if !matches!(value, b"yes" | b"no") => {
                    return Err(args.report(
                        &[b"unrecognized --elf-stt-common= option `", value, b"'"].concat(),
                    ))
                }
                _ => {}
            }
            if key.ends_with("-symbols")
                && !matches!(
                    key,
                    "keep-section-symbols" | "keep-file-symbols" | "prefix-symbols"
                )
                || key == "redefine-syms"
            {
                let singular = key.strip_suffix('s').unwrap();
                let list = fs::read(path(value)).map_err(|e| {
                    if e.kind() == std::io::ErrorKind::NotFound {
                        args.report(&[b"'", value, b"': No such file"].concat());
                    }
                    let reason = bu_diag::file_error(&e);
                    args.report(&[b"cannot open '", value, b"': ", reason.as_bytes()].concat())
                })?;
                for (n, line) in list.split(|b| *b == b'\n').enumerate() {
                    let spec = line.split(|b| *b == b'#').next().unwrap().trim_ascii();
                    if spec.is_empty() {
                        continue;
                    }
                    let name = if singular == "redefine-sym" {
                        let at = spec
                            .iter()
                            .position(u8::is_ascii_whitespace)
                            .ok_or_else(|| bad("expected old and new symbol names"))?;
                        [&spec[..at], b"=", spec[at..].trim_ascii()].concat()
                    } else {
                        let mut words = spec.split(u8::is_ascii_whitespace);
                        let name = words.next().unwrap_or_default().to_vec();
                        if words.next().is_some() {
                            let place = format!(":{}: Ignoring rubbish found on this line", n + 1);
                            args.report(&[value, place.as_bytes()].concat());
                        }
                        name
                    };
                    args.opts.entry(singular).or_default().push(name);
                }
            } else if key == "target" {
                // Of -F, -I, and -O, the last to name a side decides.
                for side in ["input-target", "output-target"] {
                    args.opts.entry(side).or_default().push(value.to_vec())
                }
            } else {
                args.opts.entry(key).or_default().push(value.to_vec())
            }
        }
        if args.has("globalize-symbol") && args.has("keep-global-symbol") {
            return Err(args
                .report(b"--globalize-symbol(s) is incompatible with -G/--keep-global-symbol(s)"));
        }
        let mut renames = BTreeMap::new();
        for (old, new) in args.values("redefine-sym").filter_map(|s| pair(s).ok()) {
            if renames.insert(old, new).is_some() {
                let text = b"--redefine-sym: Multiple redefinition of symbol \"";
                return Err(args.report(&[text, old, b"\""].concat()));
            }
        }
        let mut targets = std::collections::BTreeSet::new();
        for new in renames.values() {
            if !targets.insert(new) {
                let end = b"\" is target of more than one redefinition";
                return Err(args.report(&[b"--redefine-sym: Symbol \"", *new, end].concat()));
            }
        }
        args.interleave()?;
        Ok(args)
    }
    /// The format of the output, which is the input's by default.
    pub fn output(&self) -> Option<&[u8]> {
        self.get("output-target").or(self.get("input-target"))
    }
    /// Whether the output is raw binary.
    pub fn flat(&self) -> bool {
        self.output() == Some(b"binary")
    }
    /// Whether the input is raw binary, whatever it looks like.
    pub fn raw(&self) -> bool {
        self.get("input-target") == Some(b"binary")
    }
    /// Refuse a value of the wrong form before any file is read.
    fn check(&self, option: &str, value: &[u8]) -> Result<()> {
        let format =
            |end: &str| Err(self.report(format!("bad format for --{option}{end}").as_bytes()));
        match option {
            "add-section" | "update-section" | "dump-section" | "rename-section"
            | "set-section-flags" | "redefine-sym"
                if pair(value).is_err() =>
            {
                format("")
            }
            "set-section-alignment" if pair(value).is_err() => format(": argument needed"),
            "change-section-address"
            | "adjust-section-vma"
            | "change-section-lma"
            | "change-section-vma"
                if parts::address(value).is_err() =>
            {
                format("")
            }
            "set-start" | "pad-to" | "gap-fill" | "adjust-start" | "change-start"
            | "change-addresses" | "adjust-vma" => {
                let signed = !matches!(option, "set-start" | "pad-to" | "gap-fill");
                let digits = value.strip_prefix(b"-").filter(|_| signed).unwrap_or(value);
                match number(digits) {
                    Err(_) => {
                        let start = format!("--{option}: bad number: ");
                        Err(self.report(&[start.as_bytes(), value].concat()))
                    }
                    Ok(n) if option == "gap-fill" && n > 255 => {
                        let low = n & 255;
                        let text =
                            format!("Warning: truncating gap-fill from 0x{n:x} to 0x{low:x}");
                        self.report(text.as_bytes());
                        Ok(())
                    }
                    Ok(_) => Ok(()),
                }
            }
            "reverse-bytes" if !number(value).is_ok_and(|n| n > 0 && n.is_multiple_of(2)) => {
                Err(self.report(b"number of bytes to reverse must be positive and even"))
            }
            "interleave" if !value.is_empty() && !number(value).is_ok_and(|n| n > 0) => {
                Err(self.report(b"interleave must be positive"))
            }
            "byte" if number(value).is_err() => {
                Err(self.report(b"byte number must be non-negative"))
            }
            "interleave-width" if !number(value).is_ok_and(|n| n > 0) => {
                Err(self.report(b"interleave width must be positive"))
            }
            _ => Ok(()),
        }
    }
    /// Report a problem in the reference's form. The error it returns is already reported.
    pub fn report(&self, message: &[u8]) -> Error {
        let line = [self.cmd.as_bytes(), b": ", message, b"\n"].concat();
        let _ = std::io::stderr().lock().write_all(&line);
        bad("")
    }
    /// A file that an option names cannot be read.
    pub fn missing(&self, file: &[u8], e: &Error) -> Error {
        let reason = bu_diag::file_error(e);
        self.report(&[b"cannot open: ", file, b": ", reason.as_bytes()].concat())
    }
    /// The number of bytes per group, the first one to copy, and how many.
    pub fn interleave(&self) -> Result<Option<(usize, usize, usize)>> {
        let Some(v) = self.get("interleave") else {
            if self.has("byte") {
                return Err(self.report(b"byte number must be less than interleave"));
            }
            return Ok(None);
        };
        let stride = if v.is_empty() { 4 } else { number(v)? };
        let width = self.get("interleave-width").map_or(Ok(1), number)?;
        let Some(byte) = self.get("byte") else {
            return Err(self.report(b"interleave start byte must be set with --byte"));
        };
        let first = number(byte)?;
        if first >= stride {
            return Err(self.report(b"byte number must be less than interleave"));
        }
        if width > stride - first {
            return Err(
                self.report(b"interleave width must be less than or equal to interleave - byte`")
            );
        }
        Ok(Some((stride as usize, first as usize, width as usize)))
    }
    pub fn has(&self, name: &str) -> bool {
        self.opts.contains_key(name)
    }
    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.opts.get(name)?.last().map(Vec::as_slice)
    }
    pub fn values(&self, name: &str) -> impl Iterator<Item = &[u8]> {
        self.opts.get(name).into_iter().flatten().map(Vec::as_slice)
    }
    pub fn matches(&self, key: &str, name: &[u8]) -> bool {
        let wild = key.contains("section") || key == "remove-relocations" || self.has("wildcard");
        let mut found = false;
        for pattern in self.values(key) {
            if !wild {
                found |= pattern == name;
                continue;
            }
            let pat = pattern.strip_prefix(b"!").unwrap_or(pattern);
            if glob(pat, name) {
                if pat != pattern {
                    return false;
                }
                found = true
            }
        }
        found
    }
}

pub(super) fn glob(pattern: &[u8], name: &[u8]) -> bool {
    bu_walk::matches_bytes(pattern, name, false)
}

#[test]
fn help_names_every_option() {
    let missing = |table: Vec<Spec>, help| bu_opt::unlisted(&table, help);
    let help = include_str!("strip.txt");
    assert_eq!(missing([shared(), strip()].concat(), help), [""; 0]);
    let help = include_str!("objcopy.txt");
    assert_eq!(missing([shared(), copy()].concat(), help), [""; 0]);
}
