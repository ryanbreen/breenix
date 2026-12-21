use bu_terminfo::Entry;
use std::{
    env,
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};
fn invalid() -> io::Error {
    io::Error::other("invalid tab stop list")
}
fn run(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut term = env::var_os("TERM").unwrap_or_else(|| "xterm".into());
    let (mut debug, mut dry) = (false, false);
    let mut list = String::new();
    let mut margin = 0usize;
    while let Some(a) = args.next() {
        let s = a.to_str().ok_or_else(invalid)?;
        let preset = match s {
            "-V" | "--version" => {
                return writeln!(
                    io::stdout(),
                    "{}",
                    bu_diag::version_line("tabs", env!("CARGO_PKG_VERSION"))
                )
            }
            "--help" => {
                return writeln!(
                    io::stdout(),
                    "Usage: tabs [-dn] [-T type] [-interval | stop,...]
Use +N for relative stops. Inspect with -d and suppress changes with -n."
                )
            }
            "-d" => {
                debug = true;
                continue;
            }
            "-dn" | "-nd" => {
                debug = true;
                dry = true;
                continue;
            }
            "-n" => {
                dry = true;
                continue;
            }
            "-T" => {
                term = args.next().ok_or_else(invalid)?;
                continue;
            }
            s if s.starts_with("-T") => {
                term = s[2..].into();
                continue;
            }
            s if s.starts_with("+m") => {
                margin = if s.len() == 2 {
                    10
                } else {
                    s[2..].parse().map_err(|_| invalid())?
                };
                continue;
            }
            "-a" => "1,10,16,36,72",
            "-a2" => "1,10,16,40,72",
            "-c" => "1,8,12,16,20,55",
            "-c2" => "1,6,10,14,49",
            "-c3" => "1,6,10,14,18,22,26,30,34,38,42,46,50,54,58,62,67",
            "-f" => "1,7,11,15,19,23",
            "-p" => "1,5,9,13,17,21,25,29,33,37,41,45,49,53,57,61",
            "-s" => "1,10,55",
            "-u" => "1,12,20,44",
            s if s.starts_with('-') => &s[1..],
            s => {
                if !list.is_empty() {
                    list.push(',')
                }
                list.push_str(s);
                continue;
            }
        };
        list = preset.into();
    }
    if list.is_empty() {
        list = "8".into()
    }
    let db = Entry::load(&term)?;
    let width = env::var("COLUMNS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&w| w > 0)
        .unwrap_or(db.columns())
        .min(65535);
    if margin >= width {
        return Err(invalid());
    }
    let mut stops = vec![];
    let repeated = !list.contains([',', ' ']);
    if repeated {
        let step = list.parse::<u16>().map_err(|_| invalid())? as usize;
        if step > 0 {
            stops.extend((1 + margin..=width).step_by(step));
        }
    } else {
        let mut prev = 0usize;
        for s in list.split([',', ' ']) {
            let mut n = s.parse::<u16>().map_err(|_| invalid())? as usize;
            if s.starts_with('+') {
                n += prev
            }
            if n <= prev {
                return Err(invalid());
            }
            prev = n;
            if n + margin <= width {
                stops.push(n + margin)
            }
        }
    }
    let (Some(clear), Some(set)) = (db.text("tbc"), db.text("hts")) else {
        return Err(io::Error::other("terminal lacks hardware tab stops"));
    };
    let mut out = io::stdout().lock();
    if !dry {
        out.write_all(clear)?;
        out.write_all(b"\r")?;
        let mut pos = 1;
        for &n in &stops {
            out.write_all(&vec![b' '; n - pos])?;
            out.write_all(set)?;
            pos = n;
        }
        if !stops.is_empty() {
            if repeated {
                out.write_all(&vec![b' '; width - pos])?
            }
            out.write_all(b"\r")?;
        }
    }
    if debug {
        writeln!(out, "tabs {list}")?;
        for i in 1..=width {
            out.write_all(&[match i % 10 {
                0 => 48 + (i / 10 % 10) as u8,
                5 => b'+',
                _ => b'-',
            }])?;
        }
        writeln!(out)?;
        for i in 1..=width {
            out.write_all(if stops.binary_search(&i).is_ok() {
                b"*"
            } else {
                b"-"
            })?;
        }
        writeln!(out)?;
        writeln!(out, "{}", vec!["*"; stops.len()].join("\t"))?;
    }
    out.flush()
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    if let Err(e) = run(argv.skip(1)) {
        eprintln!("tabs: {e}");
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
