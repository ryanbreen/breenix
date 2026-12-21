//! Program fragments stay in command-line order. An include, unlike -f,
//! doesn't consume the position of the main program. See the GNU Awk
//! User's Guide, sections 2.2, 2.5.1 and 2.7.
use super::{parser::unescape, raw, syntax, ByteSlice, OsStr, OsStrExt, OsStringExt};
use bu_opt::{
    Arg::{self, Flag, Optional, Required},
    Spec,
};
use std::{
    collections::HashSet,
    env,
    ffi::OsString,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

#[derive(Default)]
pub struct Config {
    pub version: &'static str,
    pub source: String,
    pub args: Vec<Vec<u8>>,
    pub vars: Vec<(String, Vec<u8>)>,
    pub csv: bool,
    pub big: bool,
    pub bytes: bool,
    pub posix: bool,
    pub traditional: bool,
    pub sandbox: bool,
    pub exec: bool,
    pub non_decimal: bool,
    pub dump: Option<OsString>,
}

const OPTIONS: &[(char, &str, Arg, &str)] = &[
    (
        'F',
        "field-separator",
        Required,
        "Set FS before running BEGIN",
    ),
    (
        'v',
        "assign",
        Required,
        "Set NAME=VALUE before running BEGIN",
    ),
    ('f', "file", Required, "Read program text from a file or -"),
    ('e', "source", Required, "Append program text"),
    (
        'E',
        "exec",
        Required,
        "Read a program file and treat all remaining arguments as paths",
    ),
    (
        'i',
        "include",
        Required,
        "Read a library once using AWKPATH",
    ),
    (
        'k',
        "csv",
        Flag,
        "Parse comma-separated records with quoted fields",
    ),
    ('b', "characters-as-bytes", Flag, "Count bytes in strings"),
    ('c', "traditional", Flag, "Use traditional awk rules"),
    ('P', "posix", Flag, "Use POSIX awk rules"),
    (
        'r',
        "re-interval",
        Flag,
        "Allow interval quantifiers (default)",
    ),
    (
        'S',
        "sandbox",
        Flag,
        "Forbid external commands and redirections",
    ),
    ('M', "bignum", Flag, "Use arbitrary-precision integers"),
    (
        'n',
        "non-decimal-data",
        Flag,
        "Read octal and hex numbers in data",
    ),
    ('N', "use-lc-numeric", Flag, "Use the system decimal point"),
    (
        'L',
        "lint",
        Optional,
        "Warn about portability (fatal, invalid or no-ext)",
    ),
    (
        't',
        "lint-old",
        Flag,
        "Warn about features absent from early awk",
    ),
    (
        'd',
        "dump-variables",
        Optional,
        "List final globals in a file (default awkvars.out)",
    ),
    (
        'o',
        "pretty-print",
        Optional,
        "Write formatted source without running it",
    ),
    (
        'g',
        "gen-pot",
        Flag,
        "Extract strings marked for translation",
    ),
    ('O', "optimize", Flag, "Allow optimization (default)"),
    ('s', "no-optimize", Flag, "Interpret without optimization"),
    (
        'l',
        "load",
        Required,
        "Request a dynamic module (unavailable)",
    ),
    ('D', "debug", Optional, "Request the debugger (unavailable)"),
    ('p', "profile", Optional, "Request profiling (unavailable)"),
    ('I', "trace", Flag, "Request bytecode tracing (unavailable)"),
    ('C', "copyright", Flag, "Show license information"),
    ('V', "version", Flag, "Show version information"),
    ('h', "help", Flag, "Show this summary"),
];

fn help(name: &str) -> String {
    let mut s=format!("Usage: {name} [OPTIONS] [--] 'PROGRAM' [FILE | NAME=VALUE]...\n       {name} [OPTIONS] -f SCRIPT [--] [FILE | NAME=VALUE]...\nRun pattern-action rules on successive records. With no files, read standard input.\n");
    for &(ch, long, arg, desc) in OPTIONS {
        let suffix = match arg {
            Flag => "",
            Required => " ARG",
            Optional => "[=ARG]",
        };
        s.push_str(&format!(
            "  -{ch}, {:31} {desc}\n",
            format!("--{long}{suffix}")
        ));
    }
    s.push_str("  -W OPTION                        Select a long option by name\n  --                               End option processing\n");
    s
}

fn output(s: impl AsRef<[u8]>) -> Result<Option<Config>, Vec<u8>> {
    bu_io::stdout(|out| out.write_all(s.as_ref())).map_err(|e| bu_diag::file_error(&e))?;
    Ok(None)
}

pub fn assignment(word: &[u8], bytes: bool) -> Option<(String, Vec<u8>)> {
    let sep = word.iter().position(|&b| b == b'=')?;
    let name = std::str::from_utf8(&word[..sep]).ok()?;
    let value = &word[sep + 1..];
    if name.is_empty()
        || !name
            .bytes()
            .enumerate()
            .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()))
    {
        return None;
    }
    Some((name.into(), unescape(value, bytes)))
}

#[derive(Default)]
struct Sources {
    loaded: HashSet<PathBuf>,
    text: String,
}

fn locate(name: &OsStr) -> PathBuf {
    if name.as_bytes().contains(&b'/') {
        return PathBuf::from(name);
    }
    let search = env::var_os("AWKPATH")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ".:/usr/share/awk".into());
    for suffix in ["", ".awk"] {
        for dir in env::split_paths(&search) {
            let mut file = name.to_owned();
            file.push(suffix);
            let path = dir.join(file);
            if path.is_file() {
                return path;
            }
        }
    }
    Path::new("/usr/share/awk").join(name)
}

fn load_error(module: &[u8]) -> Vec<u8> {
    [
        b"fatal: cannot open shared library \x60".as_slice(),
        module,
        b"' for reading: No such file or directory",
    ]
    .concat()
}

impl Sources {
    fn file(&mut self, name: &OsStr, once: bool, depth: usize) -> Result<(), Vec<u8>> {
        let stdin = name == "-" || name == "/dev/stdin";
        let path = if stdin {
            PathBuf::from("-")
        } else {
            locate(name)
        };
        let identity = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if !self.loaded.insert(identity) && once {
            return Ok(());
        }
        if depth > 128 {
            return Err("fatal: too many nested includes".into());
        }
        let mut src = Vec::new();
        let result = if stdin {
            io::stdin().read_to_end(&mut src)
        } else {
            fs::File::open(&path).and_then(|mut file| file.read_to_end(&mut src))
        };
        result.map_err(|e| {
            [
                b"fatal: cannot open source file \x60".as_slice(),
                name.as_bytes(),
                b"' for reading: ",
                bu_diag::file_error(&e).as_bytes(),
            ]
            .concat()
        })?;
        self.append(&syntax(&src), depth)
    }

    fn append(&mut self, src: &str, depth: usize) -> Result<(), Vec<u8>> {
        for line in src.lines() {
            let mut rest = line;
            loop {
                let start = rest.trim_ascii_start();
                let (prefix, arg) = if let Some(arg) = start.strip_prefix("@include") {
                    ("include", arg)
                } else if let Some(arg) = start.strip_prefix("@load") {
                    ("load", arg)
                } else {
                    break;
                };
                let Some((file, tail)) = arg
                    .trim_ascii_start()
                    .strip_prefix('"')
                    .and_then(|s| s.split_once('"'))
                else {
                    return Err(format!("syntax error in @{prefix}").into_bytes());
                };
                if prefix == "load" {
                    return Err(load_error(&raw(file)));
                }
                self.file(OsStr::from_bytes(&raw(file)), true, depth + 1)?;
                rest = tail.trim_ascii_start().trim_start_matches(';');
            }
            self.text.push_str(rest);
            self.text.push('\n');
        }
        Ok(())
    }
}

// Limit each getopt call to one option word and its possible argument.
// This preserves clusters and long abbreviations while allowing -E to
// stop option processing even when the next word looks like a flag.
fn takes_next(word: &str) -> bool {
    if let Some(long) = word.strip_prefix("--") {
        return OPTIONS
            .iter()
            .any(|&(_, s, a, _)| s.starts_with(long) && a == Required);
    }
    let mut chars = word[1..].chars();
    while let Some(c) = chars.next() {
        if let Some(&(_, _, arg, _)) = OPTIONS.iter().find(|&&(short, _, _, _)| short == c) {
            if arg != Flag {
                return arg == Required && chars.as_str().is_empty();
            }
        }
    }
    false
}

pub fn parse(
    version: &'static str,
    mut argv: impl Iterator<Item = OsString>,
) -> Result<Option<Config>, (u8, Vec<u8>)> {
    let path = argv.next().unwrap_or_default();
    let name = Path::new(&path).file_name().unwrap_or(OsStr::new("gawk"));
    parse_options(name, version, &argv.collect::<Vec<_>>()).map_err(|e| {
        let status = if e.starts_with(b"fatal:") || e.windows(7).any(|w| w == b": fatal") {
            2
        } else {
            1
        };
        (status, [name.as_bytes(), b": ", &e, b"\n"].concat())
    })
}

fn parse_options(
    program: &OsStr,
    version: &'static str,
    mut args: &[OsString],
) -> Result<Option<Config>, Vec<u8>> {
    let display = program.as_bytes().diagnostic().to_string();
    let name = display.as_str();
    let specs: Vec<_> = OPTIONS
        .iter()
        .map(|&(ch, long, arg, _)| Spec::new(long, Some(ch), arg))
        .collect();
    let mut config = Config {
        version,
        posix: env::var_os("POSIXLY_CORRECT").is_some(),
        args: vec![program.as_bytes().to_vec()],
        ..Config::default()
    };
    let mut assignments = Vec::new();
    let mut sources = Sources::default();
    let mut main = false;
    let mut lint = None;
    let mut pretty = None;
    let mut pot = false;
    while let Some(arg) = args.first() {
        if config.exec {
            break;
        }
        let word = syntax(arg.as_bytes());
        if word == "--" {
            args = &args[1..];
            break;
        }
        if !word.starts_with('-') || word == "-" {
            break;
        }
        let word = if let Some(suffix) = word.strip_prefix("-W") {
            let long = if suffix.is_empty() {
                args = &args[1..];
                &syntax(
                    args.first()
                        .ok_or("option requires an argument -- 'W'")?
                        .as_bytes(),
                )
            } else {
                suffix
            };
            format!("--{long}")
        } else {
            word
        };
        let count = if args.len() > 1 && takes_next(&word) {
            2
        } else {
            1
        };
        let mut words = args[..count].to_vec();
        words[0] = OsString::from_vec(raw(&word));
        let options = match bu_opt::parse(&specs, &words, true) {
            Ok(parsed) => parsed.options,
            Err(e)
                if main
                    && !config.posix
                    && (e.starts_with("invalid option")
                        || e.starts_with("unrecognized option")) =>
            {
                break
            }
            Err(e) => {
                return Err(format!("{e}\nTry '{name} --help' for more information.").into_bytes())
            }
        };
        args = &args[count..];
        for opt in options {
            let value = opt.value.unwrap_or_default();
            let bytes = value.as_bytes();
            let s = syntax(bytes);
            match opt.name {
                "help" => return output(help(name)),
                "version" => return output(format!("{}\n", bu_diag::version_line(name, version))),
                "copyright" => {
                    return output(format!("Breenix Wonderland gawk\n{}", bu_diag::LICENSE))
                }
                "assign" | "field-separator" => assignments.push((opt.name, bytes.to_vec())),
                "file" | "exec" | "include" => {
                    let library = opt.name == "include";
                    sources.file(value, library, 0)?;
                    main |= !library;
                    config.exec = opt.name == "exec";
                }
                "source" => {
                    sources.append(&s, 0)?;
                    main = true;
                }
                "posix" => config.posix = true,
                "traditional" => config.traditional = true,
                "sandbox" => config.sandbox = true,
                "bignum" => config.big = true,
                "non-decimal-data" => config.non_decimal = true,
                "csv" => config.csv = true,
                "characters-as-bytes" => config.bytes = true,
                "load" => return Err(load_error(bytes)),
                "debug" | "profile" | "trace" => {
                    return Err(
                        format!("fatal: --{} is not supported in this build", opt.name)
                            .into_bytes(),
                    )
                }
                "dump-variables" => {
                    config.dump = Some(if value.is_empty() {
                        "awkvars.out".into()
                    } else {
                        value.to_owned()
                    })
                }
                "lint" | "lint-old" => {
                    lint = Some(if opt.name == "lint-old" { "old" } else { &s }.to_owned())
                }
                "pretty-print" => {
                    pretty = Some(if value.is_empty() {
                        OsString::from("awkprof.out")
                    } else {
                        value.to_owned()
                    })
                }
                "gen-pot" => pot = true,
                // Intervals are always enabled. The single Breenix locale
                // uses a decimal point, and evaluation has no optimizer.
                "re-interval" | "use-lc-numeric" | "optimize" | "no-optimize" => {}
                _ => unreachable!(),
            }
        }
    }
    if !main {
        let (program, remaining) = args
            .split_first()
            .ok_or_else(|| format!("missing program\nTry '{name} --help' for more information."))?;
        sources.append(&syntax(program.as_bytes()), 0)?;
        args = remaining;
    }
    if config.posix {
        config.traditional = true;
        config.bytes = false;
        config.non_decimal = false;
    }
    // --posix cancels -b, but the C locale itself is single-byte.
    config.bytes |= ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .filter_map(env::var_os)
        .find(|v| !v.is_empty())
        .is_none_or(|v| v == "C" || v == "POSIX");
    for (kind, value) in assignments {
        let bytes = value.as_slice();
        let s = syntax(bytes);
        match kind {
            "assign" => config
                .vars
                .push(assignment(bytes, config.bytes).ok_or_else(|| {
                    if !bytes.contains(&b'=') {
                        return b"option requires an assignment -- 'v'".to_vec();
                    }
                    let var = bytes.split(|&b| b == b'=').next().unwrap_or_default();
                    [
                        b"fatal: \x60".as_slice(),
                        var,
                        b"' is not a legal variable name",
                    ]
                    .concat()
                })?),
            "field-separator" => config.vars.push((
                "FS".into(),
                if config.traditional && !config.posix && s == "t" {
                    "\t".into()
                } else {
                    unescape(bytes, config.bytes)
                },
            )),
            _ => unreachable!(),
        }
    }
    config
        .args
        .extend(args.iter().map(|s| s.as_bytes().to_vec()));
    config.source = sources.text;
    if let Some(mode) = lint {
        lint_source(name, &config.source, &mode)?;
        config.vars.push((
            "LINT".into(),
            if mode.is_empty() {
                "1".into()
            } else {
                raw(&mode)
            },
        ));
    }
    if pot {
        return output(raw(&messages(&config.source)));
    }
    if let Some(path) = pretty {
        super::parser::parse(&config.source)?;
        let text = raw(&indent(&config.source));
        if path == "-" {
            return output(&text);
        }
        fs::write(&path, text).map_err(|e| {
            format!(
                "{}: {}",
                path.as_bytes().diagnostic(),
                bu_diag::file_error(&e)
            )
        })?;
        return Ok(None);
    }
    Ok(Some(config))
}

pub(super) fn dump(
    path: &OsStr,
    vars: &std::collections::HashMap<String, super::Value>,
) -> Result<(), String> {
    use super::Value::*;
    let mut names = vars.keys().collect::<Vec<_>>();
    names.sort_unstable();
    let mut text = String::new();
    for name in names {
        let value = &vars[name];
        let desc = match value {
            Str(s) | Input(s) => format!("{:?}", s.diagnostic().to_string()),
            Num(_) | Big(_) => syntax(&value.text()),
            Unset => "uninitialized".to_owned(),
            Arr(a) => format!("array, {} elements", a.borrow().len()),
        };
        text.push_str(&format!("{name}: {desc}\n"));
    }
    if path == "-" {
        bu_io::stdout(|out| out.write_all(text.as_bytes())).map_err(|e| bu_diag::file_error(&e))?;
    } else {
        fs::write(path, text).map_err(|e| {
            format!(
                "{}: {}",
                path.as_bytes().diagnostic(),
                bu_diag::file_error(&e)
            )
        })?;
    }
    Ok(())
}

// Keep quoted strings, escaped quotes and comments out of source-level
// warnings and brace counting. Spans retain the original spelling.
fn spans(mut line: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        line = line.trim_ascii_start();
        let first = line.chars().next()?;
        let mut end = first.len_utf8();
        if first == '#' {
            return None;
        }
        if first == '"' {
            let mut escaped = false;
            for ch in line[1..].chars() {
                end += ch.len_utf8();
                if !escaped && ch == '"' {
                    break;
                }
                escaped = !escaped && ch == '\\';
            }
        } else if first.is_ascii_alphanumeric() || first == '_' {
            end = line
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(line.len());
        }
        let (word, rest) = line.split_at(end);
        line = rest;
        Some(word)
    })
}

fn lint_source(name: &str, src: &str, mode: &str) -> Result<(), String> {
    let mut seen = HashSet::new();
    for (line, text) in src.lines().enumerate() {
        for token in spans(text) {
            let problem = match token {
                "function" | "nextfile" | "getline" | "delete" if mode == "old" => {
                    "not supported in old awk"
                }
                "BEGINFILE" | "ENDFILE" | "switch" | "gensub" | "patsplit" | "asort" | "asorti"
                | "systime" | "strftime" | "mktime" | "typeof" | "isarray"
                    if !matches!(mode, "invalid" | "no-ext") =>
                {
                    "a gawk extension"
                }
                _ => continue,
            };
            if seen.insert(token) {
                let reason = format!("cmd. line:{}: \x60{token}' is {problem}", line + 1);
                if mode == "fatal" {
                    return Err(format!("fatal: {reason}"));
                }
                eprintln!("{name}: warning: {reason}");
            }
        }
    }
    Ok(())
}

fn messages(src: &str) -> String {
    let mut result = String::new();
    for (i, line) in src.lines().enumerate() {
        let mut marked = false;
        for token in spans(line) {
            if marked && token.starts_with('"') {
                result.push_str(&format!(
                    "#: cmd. line:{}\nmsgid {token}\nmsgstr \"\"\n\n",
                    i + 1
                ));
            }
            marked = token == "_";
        }
    }
    result
}

fn indent(src: &str) -> String {
    let mut out = String::new();
    let mut depth = 0_usize;
    for line in src.lines() {
        let line = line.trim_ascii();
        let pad = depth.saturating_sub(usize::from(line.starts_with('}')));
        if !line.is_empty() {
            out.push_str(&"\t".repeat(pad));
        }
        out.push_str(line);
        out.push('\n');
        for token in spans(line) {
            match token {
                "{" => depth += 1,
                "}" => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
    }
    out
}
