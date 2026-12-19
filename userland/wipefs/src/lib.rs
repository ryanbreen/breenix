#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};
const OPTIONS: &[Spec] = &[
    Spec::new("all", Some('a'), Arg::Flag),
    Spec::new("no-act", Some('n'), Arg::Flag),
    Spec::new("offset", Some('o'), Arg::Required),
    Spec::new("quiet", Some('q'), Arg::Flag),
    Spec::new("noheadings", Some('i'), Arg::Flag),
    Spec::new("types", Some('t'), Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const HELP:&str="Usage: wipefs [-anqi] [-o OFFSET] [-t TYPES] IMAGE...\nList signatures by default. Erasure changes only the identifying bytes.\n  -a, --all        Remove filesystem signatures and preserve partition tables\n  -n, --no-act     Show the operation without writing\n  -o, --offset N   Select a signature by decimal or hexadecimal offset\n  -q, --quiet      Omit erasure reports\n  -i, --noheadings Omit column names\n  -t, --types LIST Select comma-separated types\n  -h, --help     Show this guide\n  -V, --version  Show the version\n";
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("wipefs");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for opt in &parsed.options {
        match opt.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    let mut out = io::stdout().lock();
    match run(&parsed, &mut out).and_then(|code| {
        out.flush()?;
        Ok(code)
    }) {
        Ok(code) => ExitCode::from(code),
        Err(e) => diag.error(e, 1),
    }
}

use std::{os::unix::ffi::OsStrExt, path::Path};
fn run(p: &Parsed<'_>, out: &mut impl Write) -> io::Result<u8> {
    let has = |n| p.options.iter().any(|o| o.name == n);
    if p.operands.is_empty() || has("all") && has("offset") {
        return Err(io::Error::other("expected an image and one selection mode"));
    }
    let erase = has("all") || has("offset");
    let write = erase && !has("no-act");
    let mut offsets = Vec::new();
    for opt in p.options.iter().filter(|o| o.name == "offset") {
        let s = opt.value.unwrap().to_str().unwrap_or("");
        offsets.push(
            s.strip_prefix("0x")
                .map_or_else(|| s.parse::<u64>(), |v| u64::from_str_radix(v, 16))
                .map_err(|_| io::Error::other("invalid offset"))?,
        )
    }
    let types = p
        .options
        .iter()
        .find(|o| o.name == "types")
        .and_then(|o| o.value);
    let mut rows = Vec::new();
    if !has("noheadings") {
        rows.push(["DEVICE", "OFFSET", "TYPE", "UUID", "LABEL"].map(|s| s.as_bytes().to_vec()))
    }
    let head = rows.len();
    for name in &p.operands {
        let path = Path::new(name);
        let mut file = bu_probe::image(path, write)?;
        let mut seen = Vec::new();
        loop {
            let signatures = bu_probe::probe(&mut file)?;
            let mut removed = false;
            for sig in signatures {
                if types.is_some_and(|s| !bu_mount::matches(s, sig.kind.as_ref()))
                    || !offsets.is_empty() && !offsets.contains(&sig.offset)
                    || seen.contains(&sig.offset)
                {
                    continue;
                }
                seen.push(sig.offset);
                if !erase {
                    let device = path.file_name().unwrap_or(name);
                    rows.push([
                        device.as_bytes().to_vec(),
                        format!("{:#x}", sig.offset).into_bytes(),
                        sig.kind.as_bytes().to_vec(),
                        sig.uuid.into_bytes(),
                        sig.label,
                    ]);
                    continue;
                }
                if sig.partition {
                    if !has("quiet") {
                        writeln!(io::stderr(), "wipefs: ignoring nested \"{}\" partition table on image", sig.kind)?;
                    }
                    continue;
                }
                if write {
                    bu_probe::erase(&mut file, &sig)?;
                    removed = true
                }
                if !has("quiet") {
                    out.write_all(name.as_bytes())?;
                    write!(
                        out,
                        ": {} bytes were erased at offset 0x{:08x} ({}):",
                        sig.bytes.len(),
                        sig.offset,
                        sig.kind
                    )?;
                    for b in &sig.bytes {
                        write!(out, " {b:02x}")?
                    }
                    writeln!(out)?
                }
            }
            if !removed {
                break;
            }
        }
    }
    if rows.len() > head {
        let mut widths = [0; 5];
        for row in &rows {
            for (n, v) in row.iter().enumerate() {
                widths[n] = widths[n].max(v.len())
            }
        }
        for row in rows {
            let last = row.iter().rposition(|s| !s.is_empty()).unwrap_or(0);
            for i in 0..=last {
                out.write_all(&row[i])?;
                if i < last {
                    out.write_all(&vec![32; widths[i] + 1 - row[i].len()])?
                }
            }
            writeln!(out)?
        }
    }
    Ok(0)
}
