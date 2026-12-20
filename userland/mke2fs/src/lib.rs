#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::OsString,
    io::{self, Error, Result, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::ExitCode,
};
const HELP: &str = "Usage: mke2fs [OPTIONS] IMAGE [SIZE]
Create an ext2 filesystem in a regular file.
  -t ext2     Select the filesystem type
  -L LABEL    Store up to 16 bytes of the volume name
  -m PERCENT  Reserve this share of blocks (default 5)
  -b BYTES    Use blocks of 1024, 2048, or 4096 bytes
  -N COUNT    Request this many inodes, rounded up by group
  -q          Suppress progress output
  --help      Show this guide
  --version   Show the package version
";
const OPTIONS: &[Spec] = &[
    Spec::new("t", Some('t'), Arg::Required),
    Spec::new("L", Some('L'), Arg::Required),
    Spec::new("m", Some('m'), Arg::Required),
    Spec::new("b", Some('b'), Arg::Required),
    Spec::new("N", Some('N'), Arg::Required),
    Spec::new("q", Some('q'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    run_with_args(env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(version: &str, mut argv: impl Iterator<Item = OsString>) -> ExitCode {
    let prog = argv.next().unwrap_or_default();
    let name = Path::new(&prog)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("mke2fs");
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    if parsed.options.iter().any(|o| o.name == "version") {
        return diag.version(version, 0);
    }
    if parsed.options.iter().any(|o| o.name == "help") {
        return diag.help(HELP, 0);
    }
    let mut out = io::stdout().lock();
    match run(&parsed, &mut out, name).and_then(|code| {
        out.flush()?;
        Ok(code)
    }) {
        Ok(code) => ExitCode::from(code),
        Err(e) => diag.error(e, 1),
    }
}

fn run(p: &Parsed<'_>, out: &mut impl Write, name: &str) -> Result<u8> {
    let (mut size, mut count, mut percent, mut label, mut quiet) =
        (None, None, 5.0, &[][..], false);
    for o in &p.options {
        if o.name == "q" {
            quiet = true;
            continue;
        }
        let value = o.value.unwrap();
        let s = value.to_str().unwrap_or_default();
        let invalid = |what: &str| -> Result<u8> {
            io::stderr().write_all(
                &[
                    name.as_bytes(),
                    b": invalid ",
                    what.as_bytes(),
                    b" - ",
                    value.as_bytes(),
                    b"\n",
                ]
                .concat(),
            )?;
            Ok(1)
        };
        match o.name {
            "t" => {
                if s != "ext2" {
                    return Err(Error::other("only ext2 images are supported"));
                }
            }
            "L" => label = value.as_bytes(),
            "m" => {
                percent = s.parse().unwrap_or(f64::NAN);
                if !(0.0..=50.0).contains(&percent) {
                    return invalid("reserved blocks percent");
                }
            }
            "b" => {
                size = s.parse().ok();
                if !matches!(size, Some(1024 | 2048 | 4096)) {
                    return invalid("block size");
                }
            }
            "N" => {
                count = s.parse().ok();
                if matches!(count, None | Some(0)) {
                    return invalid("number of inodes");
                }
            }
            _ => unreachable!(),
        }
    }
    let [path, rest @ ..] = p.operands.as_slice() else {
        return Err(Error::other("missing image"));
    };
    let mut file = bu_probe::image(Path::new(path), true)?;
    let bytes = match rest {
        [] => file.metadata()?.len() as usize,
        [n] => {
            let s = n.to_str().ok_or_else(|| Error::other("invalid size"))?;
            let (num, mult) = match s.as_bytes().last().map(u8::to_ascii_lowercase) {
                Some(b'k') => (&s[..s.len() - 1], 1024),
                Some(b'm') => (&s[..s.len() - 1], 1 << 20),
                Some(b'g') => (&s[..s.len() - 1], 1 << 30),
                Some(b's') => (&s[..s.len() - 1], 512),
                _ => (s, size.unwrap_or(1024)),
            };
            num.parse::<usize>()
                .ok()
                .and_then(|v| v.checked_mul(mult))
                .ok_or_else(|| Error::other("invalid size"))?
        }
        _ => return Err(Error::other("extra operand")),
    };
    let size = size.unwrap_or(if bytes < 512 << 20 { 1024 } else { 4096 });
    use std::io::IsTerminal;
    if std::io::stdin().is_terminal() && !bu_probe::probe(&mut file)?.is_empty() {
        write!(
            out,
            "Image contains an existing signature. Proceed anyway? (y,N) "
        )?;
        out.flush()?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim(), "y" | "Y" | "yes" | "YES") {
            return Ok(1);
        }
    }
    let mut random = [0; 16];
    if bu_sys::random_bytes(&mut random)? != 16 {
        return Err(Error::other("short random read"));
    }
    let uuid = bu_uuid::Uuid::v4(random);
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(Error::other)?
        .as_secs() as usize;
    let stats = bu_ext2::format(
        &mut file,
        bu_ext2::Format {
            size,
            blocks: bytes / size,
            count,
            percent,
            label,
            uuid,
            time,
        },
    )?;
    if !quiet {
        writeln!(
            out,
            "Created an ext2 filesystem with {} {}k blocks and {} inodes\nFilesystem UUID: {uuid}",
            stats.blocks,
            size / 1024,
            stats.inodes
        )?;
    }
    Ok(0)
}
