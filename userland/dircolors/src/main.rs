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
    if s.starts_with('.') {
        return Some(format!("*{s}"));
    }
    if s.starts_with('*') {
        return Some(s.to_string());
    }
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

fn rules(input: &str, source: &str) -> Result<Vec<(String, String)>, String> {
    let mut entries = vec![];
    let mut active = true;
    let mut in_terms = false;
    for (idx, line) in input.lines().enumerate() {
        let text = line.split('#').next().unwrap_or("").trim();
        if text.is_empty() {
            continue;
        }
        let Some((word, value)) = text.split_once(char::is_whitespace) else {
            return Err(format!(
                "{source}:{}: invalid line;  missing second token",
                idx + 1
            ));
        };
        let value = value.trim();
        let upper = word.to_ascii_uppercase();
        if matches!(upper.as_str(), "TERM" | "COLORTERM") {
            let terminal = env::var(&upper).unwrap_or_default();
            active = (in_terms && active) || bu_walk::matches(value, &terminal);
            in_terms = true;
            continue;
        }
        in_terms = false;
        if !active || matches!(upper.as_str(), "COLOR" | "OPTIONS" | "EIGHTBIT") {
            continue;
        }
        let Some(k) = key(word) else {
            return Err(format!("{source}:{}: unrecognized keyword {word}", idx + 1));
        };
        entries.push((k, value.into()));
    }
    Ok(entries)
}

fn main() -> ExitCode {
    let diag = Diagnostics("dircolors");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args = env::args_os().skip(1).collect::<Vec<_>>();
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
        return diag.usage(format!("extra operand '{}'", extra.to_string_lossy()), 1);
    }
    if database {
        return diag.help(DATABASE, 0);
    }
    let source = parsed
        .operands
        .first()
        .map(|p| p.to_string_lossy())
        .unwrap_or_default();
    let input = match parsed.operands.first() {
        None => DATABASE.to_string(),
        Some(path) => {
            let mut s = String::new();
            let result = if *path == "-" {
                io::stdin().read_to_string(&mut s)
            } else {
                fs::File::open(path).and_then(|mut f| f.read_to_string(&mut s))
            };
            if let Err(e) = result {
                return diag.operand(&source, bu_diag::file_error(&e));
            }
            s
        }
    };
    let entries = match rules(&input, &source) {
        Ok(r) => r,
        Err(e) => return diag.error(e, 1),
    };
    if display {
        return diag.finish(
            bu_io::stdout(|out| {
                for (k, v) in entries {
                    writeln!(out, "\x1b[{v}m{k}\t{v}\x1b[0m")?
                }
                Ok(())
            }),
            0,
        );
    }
    let Some(csh) = csh.or_else(|| {
        env::var("SHELL")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| matches!(s.rsplit('/').next(), Some("csh" | "tcsh")))
    }) else {
        return diag.error(
            "no SHELL environment variable, and no shell type option given",
            1,
        );
    };
    let mut spec = String::new();
    for (k, v) in entries {
        spec.push_str(&k.replace(':', "\\:").replace('=', "\\="));
        spec.push('=');
        spec.push_str(&v.replace(':', "\\:"));
        spec.push(':');
    }
    if bu_color::Colors::parse(&spec).is_err() {
        return diag.error("invalid color rule", 1);
    }
    let escaped = spec.replace('\'', "'\\''");
    diag.finish(
        bu_io::stdout(|out| {
            if csh {
                writeln!(out, "setenv LS_COLORS '{escaped}'")
            } else {
                writeln!(out, "LS_COLORS='{escaped}';\nexport LS_COLORS")
            }
        }),
        0,
    )
}
