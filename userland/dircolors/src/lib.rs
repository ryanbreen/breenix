#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{
    env, fs,
    io::{self, Read, Write},
    process::ExitCode,
};

const HELP: &str = "Usage: dircolors [OPTION]... [FILE]
Convert color rules to a shell assignment. Read - from standard input.
  -b, --sh, --bourne-shell   Write an assignment and export it
  -c, --csh, --c-shell       Write a setenv command
  -p, --print-database       Show the built-in terminal and file rules
  --print-ls-colors          Display each selected rule in its color
  --help, --version          Show usage or release information
";
const TABLE: &[Spec] = &[
    Spec::new("sh", Some('b'), Arg::Flag),
    Spec::new("bourne-shell", None, Arg::Flag),
    Spec::new("csh", Some('c'), Arg::Flag),
    Spec::new("c-shell", None, Arg::Flag),
    Spec::new("print-database", Some('p'), Arg::Flag),
    Spec::new("print-ls-colors", None, Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
// Breenix terminal palette. Keep this readable as a user-editable input file.
const DATABASE: &str = "TERM xterm*
TERM screen*
TERM tmux*
TERM linux
TERM breenix*
TERM bterm
TERM *color*
COLORTERM ?*
RESET 0
DIR 01;34
LINK 01;36
FIFO 33
SOCK 01;35
BLK 01;33
CHR 01;33
ORPHAN 01;31
SETUID 37;41
SETGID 30;43
STICKY_OTHER_WRITABLE 30;42
OTHER_WRITABLE 34;42
STICKY 37;44
EXEC 01;32
.tar 01;31
.gz 01;31
.zip 01;31
.jpg 01;35
.png 01;35
";
fn key(s: &str) -> Option<String> {
    Some(
        match s.to_ascii_uppercase().as_str() {
            "NORMAL" | "NORM" => "no",
            "FILE" => "fi",
            "RESET" => "rs",
            "DIR" => "di",
            "LINK" | "SYMLINK" | "LNK" => "ln",
            "FIFO" | "PIPE" => "pi",
            "SOCK" => "so",
            "DOOR" => "do",
            "BLK" | "BLOCK" => "bd",
            "CHR" | "CHAR" => "cd",
            "ORPHAN" => "or",
            "MISSING" => "mi",
            "SETUID" => "su",
            "SETGID" => "sg",
            "CAPABILITY" => "ca",
            "STICKY_OTHER_WRITABLE" => "tw",
            "OTHER_WRITABLE" => "ow",
            "STICKY" => "st",
            "EXEC" => "ex",
            "MULTIHARDLINK" => "mh",
            "LEFT" | "LEFTCODE" => "lc",
            "RIGHT" | "RIGHTCODE" => "rc",
            "END" | "ENDCODE" => "ec",
            _ => return None,
        }
        .into(),
    )
}

type Rule = (Vec<u8>, Vec<u8>);
fn rules(input: &[u8], source: &std::ffi::OsStr) -> Result<Vec<Rule>, String> {
    use std::os::unix::ffi::OsStrExt;
    let mut entries = Vec::new();
    let mut active = true;
    let mut in_terms = false;
    for (idx, line) in input.split(|&b| b == b'\n').enumerate() {
        let line = line.trim_ascii();
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        let end = line
            .windows(2)
            .position(|w| w[0].is_ascii_whitespace() && w[1] == b'#')
            .unwrap_or(line.len());
        let mut parts = line[..end].trim_ascii().splitn(2, u8::is_ascii_whitespace);
        let word = parts.next().unwrap_or_default();
        let value = parts
            .next()
            .ok_or_else(|| {
                format!(
                    "{}:{}: invalid line;  missing second token",
                    source.as_bytes().escape_ascii(),
                    idx + 1
                )
            })?
            .trim_ascii();
        let upper = word.to_ascii_uppercase();
        if matches!(upper.as_slice(), b"TERM" | b"COLORTERM") {
            let terminal = env::var_os(OsStr::from_bytes(&upper)).unwrap_or_default();
            active = (in_terms && active) || bu_walk::matches(OsStr::from_bytes(value), &terminal);
            in_terms = true;
            continue;
        }
        in_terms = false;
        if !active {
            continue;
        }
        let name = match word.first() {
            Some(b'.') => [b"*".as_slice(), word].concat(),
            Some(b'*') => word.to_vec(),
            _ => match std::str::from_utf8(word).ok().and_then(key) {
                Some(k) => k.into_bytes(),
                None => continue,
            },
        };
        entries.push((name, value.to_vec()));
    }
    Ok(entries)
}

use std::ffi::OsStr;
fn escape(out: &mut Vec<u8>, input: &[u8], key: bool) {
    for &b in input {
        if b == b'\'' {
            out.extend_from_slice(b"'\\''");
            continue;
        }
        if b == b':' || (key && b == b'=') {
            out.push(b'\\');
        }
        out.push(b);
    }
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("dircolors");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args = argv
        .skip(1)
        .map(|arg| if arg == "--c" { "--csh".into() } else { arg })
        .collect::<Vec<_>>();
    let parsed = match bu_opt::getopt_long(TABLE, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage(e, 1),
    };
    let mut csh = None;
    let mut database = false;
    let mut display = false;
    for opt in parsed.options {
        match opt.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            "print-database" => database = true,
            "print-ls-colors" => display = true,
            n => csh = Some(matches!(n, "csh" | "c-shell")),
        }
    }
    if (database || display) && csh.is_some() || database && display {
        return diag.usage(
            "options to print and generate shell output are mutually exclusive",
            1,
        );
    }
    if let Some(extra) = parsed.operands.get(usize::from(!database)) {
        return diag.usage(
            format!(
                "extra operand '{}'",
                extra.as_encoded_bytes().escape_ascii()
            ),
            1,
        );
    }
    if database {
        return diag.help(DATABASE, 0);
    }
    let source = parsed.operands.first().copied().unwrap_or_default();
    let input = match parsed.operands.first() {
        None => DATABASE.as_bytes().to_vec(),
        Some(path) => {
            let mut s = Vec::new();
            let name = bu_diag::input_name(path);
            // An open failure names the file; a failed read says so first.
            let result = if *path == "-" {
                Ok(Box::new(io::stdin()) as Box<dyn Read>)
            } else {
                fs::File::open(path).map(|f| Box::new(f) as Box<dyn Read>)
            };
            let mut input = match result {
                Ok(input) => input,
                Err(e) => {
                    return diag.error(format_args!("{name}: {}", bu_diag::file_error(&e)), 1)
                }
            };
            if let Err(e) = input.read_to_end(&mut s) {
                return diag.error(
                    format_args!("{name}: read error: {}", bu_diag::file_error(&e)),
                    1,
                );
            }
            s
        }
    };
    let entries = match rules(&input, source) {
        Ok(r) => r,
        Err(e) => return diag.error(e, 1),
    };
    if display {
        return diag.finish(
            bu_io::stdout(|out| {
                for (k, v) in entries {
                    out.write_all(
                        &[b"\x1b[".as_slice(), &v, b"m", &k, b"\t", &v, b"\x1b[0m\n"].concat(),
                    )?
                }
                Ok(())
            }),
            0,
        );
    }
    let Some(csh) = csh.or_else(|| {
        env::var_os("SHELL").filter(|s| !s.is_empty()).map(|s| {
            matches!(
                s.as_encoded_bytes().rsplit(|&b| b == b'/').next(),
                Some(b"csh" | b"tcsh")
            )
        })
    }) else {
        return diag.error(
            "no SHELL environment variable, and no shell type option given",
            1,
        );
    };
    let mut spec = Vec::new();
    for (k, v) in entries {
        escape(&mut spec, &k, true);
        spec.push(b'=');
        escape(&mut spec, &v, false);
        spec.push(b':');
    }
    diag.finish(
        bu_io::stdout(|out| {
            out.write_all(if csh {
                b"setenv LS_COLORS '"
            } else {
                b"LS_COLORS='"
            })?;
            out.write_all(&spec)?;
            out.write_all(if csh {
                b"'\n"
            } else {
                b"';\nexport LS_COLORS\n"
            })
        }),
        0,
    )
}
