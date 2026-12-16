mod database;
mod expand;
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use database::Database;
use std::{
    env,
    io::{self, BufRead, Write},
    process::ExitCode,
};

const HELP: &str = "Usage: tput [-xv] [-T TYPE] CAPABILITY [PARAMETER ...]
       tput [-xv] [-T TYPE] -S
Query a terminal or emit control bytes. Examples include clear, cols,
lines, colors, setaf N, setab N, bold, sgr0, cup ROW COL, longname,
init and reset.
  -S      Read one request per line
  -T TYPE Override TERM and ignore LINES and COLUMNS
  -x      Retain scrollback when clearing
  -v      Warn about unavailable capabilities
  -V, --version  Print the release
  --help  Print usage
";
const OPTIONS: &[Spec] = &[
    Spec::new("terminal", Some('T'), Arg::Required),
    Spec::new("script", Some('S'), Arg::Flag),
    Spec::new("keep", Some('x'), Arg::Flag),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
];
// Consume terminfo delay markers on the console without emitting pad bytes.
fn emit(out: &mut impl Write, mut bytes: &[u8]) -> io::Result<()> {
    while let Some(start) = bytes.windows(2).position(|pair| pair == b"$<") {
        out.write_all(&bytes[..start])?;
        bytes = &bytes[start + 2..];
        let mut n = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
        if bytes.get(n) == Some(&b'.') && bytes.get(n + 1).is_some_and(u8::is_ascii_digit) {
            n += 2;
        }
        if n > 0 {
            if bytes.get(n) == Some(&b'*') {
                n += 1;
            }
            if bytes.get(n) == Some(&b'/') {
                n += 1;
            }
            if bytes.get(n) == Some(&b'>') {
                bytes = &bytes[n + 1..];
                continue;
            }
        }
        out.write_all(b"$<")?;
    }
    out.write_all(bytes)
}

struct Terminal {
    db: Option<Database>,
    native: Option<reset::Entry>,
    explicit: bool,
    keep: bool,
    dumb: bool,
    term: String,
}
impl Terminal {
    fn number(&self, index: usize) -> Option<u16> {
        if let Some(db) = &self.db {
            return db.number(index);
        }
        let entry = self.native.as_ref()?;
        match index {
            0 => Some(80),
            2 if !self.dumb => Some(entry.rows),
            13 if entry.colors > 0 => Some(entry.colors),
            _ => None,
        }
    }
    fn size(&self, width: bool) -> Option<u16> {
        let key = if width { "COLUMNS" } else { "LINES" };
        let from_env = if self.explicit {
            None
        } else {
            env::var(key).ok().and_then(|v| v.parse::<u16>().ok())
        };
        from_env
            .filter(|v| *v > 0)
            .or_else(|| {
                reset::dimensions()
                    .map(|(w, h)| if width { w } else { h })
                    .filter(|v| *v > 0)
            })
            .or_else(|| self.number(if width { 0 } else { 2 }))
    }
    fn request(&self, words: &[&[u8]], out: &mut impl Write) -> io::Result<u8> {
        let mut words = words.iter().copied();
        while let Some(code) = words.next() {
            let Ok(code) = std::str::from_utf8(code) else {
                let _ = io::stderr().lock().write_all(
                    &[
                        b"tput: unknown terminfo capability '".as_slice(),
                        code,
                        b"'\n",
                    ]
                    .concat(),
                );
                return Ok(4);
            };
            match code {
                "cols" | "lines" | "colors" => {
                    let number = if code == "colors" {
                        self.number(13)
                    } else {
                        self.size(code == "cols")
                    };
                    writeln!(out, "{}", number.map(i32::from).unwrap_or(-1))?;
                }
                "longname" => {
                    let name = match &self.db {
                        Some(db) => db.name(),
                        None => self.native.as_ref().unwrap().name.as_bytes(),
                    };
                    out.write_all(name)?;
                }
                "init" | "reset" => {
                    let reset = code == "reset";
                    let mut sequence = Vec::new();
                    let bytes = if let Some(db) = &self.db {
                        for i in 0..3 {
                            let restore = if reset { db.string(122 + i) } else { None };
                            if let Some(part) = restore.or_else(|| db.string(48 + i)) {
                                sequence.extend_from_slice(part)
                            }
                        }
                        Some(sequence.as_slice())
                    } else if reset {
                        None
                    } else {
                        Some(self.native.as_ref().unwrap().init)
                    };
                    if let Err((status, message)) = reset::initialize(reset) {
                        eprintln!("tput: {message}");
                        return Ok(status);
                    }
                    emit(out, bytes.unwrap_or(reset::RIS))?;
                }
                "am" => {}
                _ => {
                    let (index, count, default): (_, usize, &[u8]) = match code {
                        "clear" => (5, 0, clear::sequence(self.keep)),
                        "bel" => (1, 0, b"\x07"),
                        "cuu1" => (19, 0, b"\x1b[A"),
                        "dl1" => (22, 0, b"\x1b[M"),
                        "smcup" => (28, 0, b"\x1b[?1049h\x1b[22;0;0t"),
                        "dim" => (30, 0, b"\x1b[2m"),
                        "smso" => (35, 0, b"\x1b[7m"),
                        "rmcup" => (40, 0, b"\x1b[?1049l\x1b[23;0;0t"),
                        "rmso" => (43, 0, b"\x1b[27m"),
                        "il1" => (53, 0, b"\x1b[L"),
                        "cud" => (107, 1, b"\x1b[%p1%dB"),
                        "cub" => (111, 1, b"\x1b[%p1%dD"),
                        "cuf" => (112, 1, b"\x1b[%p1%dC"),
                        "cuu" => (114, 1, b"\x1b[%p1%dA"),
                        "rc" => (126, 0, b"\x1b8"),
                        "sc" => (128, 0, b"\x1b7"),
                        "el1" => (269, 0, b"\x1b[1K"),
                        "op" => (297, 0, b"\x1b[39;49m"),
                        "sitm" => (311, 0, b"\x1b[3m"),
                        "bold" => (27, 0, b"\x1b[1m"),
                        "sgr0" => (39, 0, b"\x1b(B\x1b[m"),
                        "smul" => (36, 0, b"\x1b[4m"),
                        "rmul" => (44, 0, b"\x1b[24m"),
                        "rev" => (34, 0, b"\x1b[7m"),
                        "el" => (6, 0, b"\x1b[K"),
                        "ed" => (7, 0, b"\x1b[J"),
                        "home" => (12, 0, b"\x1b[H"),
                        "civis" => (13, 0, b"\x1b[?25l"),
                        "cnorm" => (16, 0, b"\x1b[?12l\x1b[?25h"),
                        "cup" => (10, 2, b"\x1b[%i%p1%d;%p2%dH"),
                        "setaf" => (
                            359,
                            1,
                            b"\x1b[%?%p1%{8}%<%t3%p1%d%e%p1%{16}%<%t9%p1%{8}%-%d%e38;5;%p1%d%;m",
                        ),
                        "setab" => (
                            360,
                            1,
                            b"\x1b[%?%p1%{8}%<%t4%p1%d%e%p1%{16}%<%t10%p1%{8}%-%d%e48;5;%p1%d%;m",
                        ),
                        _ => {
                            eprintln!("tput: unknown terminfo capability '{code}'");
                            return Ok(4);
                        }
                    };
                    let mut args = [0; 2];
                    for arg in &mut args[..count] {
                        let Some(word) = words.next() else {
                            break;
                        };
                        let Some(value) = std::str::from_utf8(word).ok().and_then(|s| {
                            if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))
                            {
                                i32::from_str_radix(hex, 16).ok()
                            } else if s.starts_with('0') {
                                i32::from_str_radix(s, 8).ok()
                            } else {
                                s.parse().ok()
                            }
                        }) else {
                            eprintln!("tput: {code} requires numeric parameters");
                            return Ok(2);
                        };
                        *arg = value;
                    }
                    let template = if let Some(db) = &self.db {
                        let Some(bytes) = db.string(index) else {
                            return Ok(1);
                        };
                        bytes
                    } else {
                        if self.dumb
                            || (matches!(code, "setaf" | "setab" | "op")
                                && self.number(13).is_none())
                        {
                            return Ok(1);
                        }
                        match (self.term.as_str(), code) {
                            ("vt100", "clear") => b"\x1b[H\x1b[J".as_slice(),
                            ("vt100" | "ansi", "civis" | "cnorm") => return Ok(1),
                            ("screen" | "screen-256color", "sgr0") => b"\x1b[m\x0f",
                            _ => default,
                        }
                    };
                    if count == 0 {
                        emit(out, template)?;
                        if code == "clear" && !self.keep {
                            if let Some(e3) = self.db.as_ref().and_then(Database::scrollback) {
                                emit(out, e3)?;
                            }
                        }
                    } else if let Some(bytes) = expand::expand(template, args) {
                        emit(out, &bytes)?
                    } else {
                        eprintln!("tput: cannot expand '{code}'");
                        return Ok(4);
                    }
                }
            }
        }
        Ok(0)
    }
}
fn main() -> ExitCode {
    let diag = Diagnostics("tput");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = env::args_os().skip(1).collect();
    let p = match bu_opt::parse(OPTIONS, &args, true) {
        Ok(p) => p,
        Err(e) => return diag.usage(e, 2),
    };
    let has = |name| p.options.iter().any(|o| o.name == name);
    if has("help") {
        return diag.help(HELP, 0);
    }
    if has("version") {
        return diag.version(env!("CARGO_PKG_VERSION"), 0);
    }
    let script = has("script");
    if script != p.operands.is_empty() {
        return diag.usage("specify capabilities or use -S", 2);
    }
    let name = p
        .options
        .iter()
        .rev()
        .find_map(|o| o.value)
        .map(ToOwned::to_owned)
        .or_else(|| env::var_os("TERM"))
        .unwrap_or_default();
    if name.is_empty() {
        return diag.error("No value for $TERM and no -T specified", 2);
    }
    let Some(name) = name.to_str() else {
        let _ = io::stderr().lock().write_all(
            &[
                b"tput: unknown terminal \"".as_slice(),
                name.as_encoded_bytes(),
                b"\"\n",
            ]
            .concat(),
        );
        return 3.into();
    };
    let terminal = Terminal {
        db: Database::load(name),
        native: reset::entry(name),
        explicit: has("terminal"),
        keep: has("keep"),
        dumb: name == "dumb",
        term: name.to_owned(),
    };
    if terminal.db.is_none() && terminal.native.is_none() {
        return diag.error(format!("unknown terminal \"{name}\""), 3);
    }
    let mut status = 0;
    let result = bu_io::stdout(|out| {
        let mut run = |words: &[&[u8]]| -> io::Result<bool> {
            let code = terminal.request(words, out)?;
            if code == 1 && has("verbose") {
                eprintln!("tput: capability unavailable for {name}")
            }
            if code != 0 {
                status = if script { 4 } else { code }
            }
            Ok(code != 4)
        };
        if script {
            for line in io::stdin().lock().split(b'\n') {
                if !run(&line?
                    .split(u8::is_ascii_whitespace)
                    .filter(|w| !w.is_empty())
                    .collect::<Vec<_>>())?
                {
                    break;
                }
            }
        } else {
            run(&p
                .operands
                .iter()
                .map(|o| o.as_encoded_bytes())
                .collect::<Vec<_>>())?;
        }
        Ok(())
    });
    diag.finish(result, status)
}
