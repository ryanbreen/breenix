use super::*;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Args {
    opts: BTreeMap<&'static str, Vec<Vec<u8>>>,
    pub files: Vec<Vec<u8>>,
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
        Spec::new("help", None, Arg::Flag),
        Spec::new("info", None, Arg::Flag),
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
        Spec::new("set-section-alignment", None, Arg::Required),
        Spec::new("set-section-flags", None, Arg::Required),
        Spec::new("reverse-bytes", None, Arg::Required),
        Spec::new("extract-dwo", None, Arg::Flag),
        Spec::new("extract-symbol", None, Arg::Flag),
        Spec::new("binary-architecture", Some('B'), Arg::Required),
        Spec::new("binary-symbol-prefix", None, Arg::Required),
        Spec::new("interleave", Some('i'), Arg::Optional),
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
        Spec::new("output", Some('o'), Arg::Required),
    ]
}

fn expand(arg: Vec<u8>, depth: u8, out: &mut Vec<Vec<u8>>) -> Result<()> {
    if depth > 16 || out.len() > 65535 {
        return Err(bad("too many response arguments"));
    }
    if let Some(path) = arg.strip_prefix(b"@") {
        if let Ok(bytes) = fs::read(OsStr::from_bytes(path)) {
            let mut word = Vec::new();
            let mut quote = None;
            let mut chars = bytes.into_iter();
            while let Some(c) = chars.next() {
                match c {
                    b'\\' => word.push(chars.next().ok_or_else(|| bad("incomplete escape"))?),
                    _ if quote == Some(c) => quote = None,
                    b'\'' | b'"' if quote.is_none() => quote = Some(c),
                    _ if c.is_ascii_whitespace() && quote.is_none() => {
                        if !word.is_empty() {
                            expand(std::mem::take(&mut word), depth + 1, out)?;
                        }
                    }
                    _ => word.push(c),
                }
            }
            if quote.is_some() {
                return Err(bad("missing closing quote"));
            }
            if !word.is_empty() {
                expand(word, depth + 1, out)?;
            }
            return Ok(());
        }
    }
    out.push(arg);
    Ok(())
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
        let mut args = Self::default();
        let mut words = Vec::new();
        for word in argv {
            expand(word.into_vec(), 0, &mut words)?;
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
                "change-start" => "adjust-start",
                name => name,
            };
            let value = opt.value.map(OsStrExt::as_bytes).unwrap_or_default();
            if key.ends_with("-symbols")
                && !matches!(
                    key,
                    "keep-section-symbols" | "keep-file-symbols" | "prefix-symbols"
                )
                || key == "redefine-syms"
            {
                let singular = key.strip_suffix('s').unwrap();
                for line in fs::read(path(value))?.split(|b| *b == b'\n') {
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
                        spec.to_vec()
                    };
                    args.opts.entry(singular).or_default().push(name);
                }
            } else {
                args.opts.entry(key).or_default().push(value.to_vec())
            }
        }
        if args.has("globalize-symbol") && args.has("keep-global-symbol") {
            return Err(bad("conflicting global symbol options"));
        }
        if (args.has("byte") || args.has("interleave-width")) && !args.has("interleave") {
            return Err(bad("missing interleave option"));
        }
        Ok(args)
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

fn glob(mut pat: &[u8], mut name: &[u8]) -> bool {
    let mut star = None;
    while !name.is_empty() {
        match pat.first() {
            Some(b'*') => {
                pat = &pat[1..];
                star = Some((pat, name))
            }
            Some(c) if *c == b'?' || *c == name[0] => {
                pat = &pat[1..];
                name = &name[1..]
            }
            _ => {
                if let Some((p, [_, tail @ ..])) = star {
                    pat = p;
                    name = tail;
                    star = Some((pat, name))
                } else {
                    return false;
                }
            }
        }
    }
    pat.iter().all(|c| *c == b'*')
}
