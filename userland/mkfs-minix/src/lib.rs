#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};
const OPTIONS: &[Spec] = &[
    Spec::new("check", Some('c'), Arg::Flag),
    Spec::new("namelength", Some('n'), Arg::Required),
    Spec::new("v2", Some('v'), Arg::Flag),
    Spec::new("version2", Some('2'), Arg::Flag),
    Spec::new("version1", Some('1'), Arg::Flag),
    Spec::new("inodes", Some('i'), Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const HELP:&str="Usage: mkfs.minix [-c] [-1|-2|-v] [-n LENGTH] [-i COUNT] IMAGE [BLOCKS]\nCreate a MINIX filesystem on a regular file in 1024-byte blocks.\n  -c, --check         Read all selected blocks before writing\n  -n, --namelength N  Reserve 14 or 30 bytes per name (default 30)\n  -v, -2              Use version 2 instead of version 1\n  -i, --inodes N      Request N inodes\n  -h, --help     Show this guide\n  -V, --version  Show the version\n";
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let mut argv = argv;
    let prog = argv.next().unwrap_or_default();
    let diag = Diagnostics(if std::path::Path::new(&prog).ends_with("mkfs-minix") {
        "mkfs-minix"
    } else {
        "mkfs.minix"
    });
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 8);
    }
    let args: Vec<_> = argv.collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 8),
    };
    for opt in &parsed.options {
        match opt.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    let mut out = io::stdout().lock();
    match run(&parsed, &mut out, diag.0, |path| {
        if let Err(e) = std::fs::metadata(path) {
            let reason = bu_diag::file_error(&e);
            let line = [
                diag.0.as_bytes(),
                b": stat of ",
                path.as_os_str().as_bytes(),
                b" failed: ",
                reason.as_bytes(),
                b"\n",
            ];
            return Err(io::Error::other(StatFailed(line.concat())));
        }
        bu_probe::image(path, true)
    })
    .and_then(|code| {
        out.flush()?;
        Ok(code)
    }) {
        Ok(code) => ExitCode::from(code),
        Err(e) => match e.get_ref().and_then(|r| r.downcast_ref::<StatFailed>()) {
            Some(StatFailed(line)) => {
                let _ = io::stderr().write_all(line);
                ExitCode::from(8)
            }
            None => diag.error(e, 8),
        },
    }
}

/// The reference's complete line for an image it cannot stat, `PROG: stat
/// of NAME failed: REASON` (mkfs suite case missing), with the name's bytes.
/// `main` writes the bytes; Display is only a fallback and does not decode them.
#[derive(Debug)]
struct StatFailed(Vec<u8>);
impl std::fmt::Display for StatFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cannot stat the image")
    }
}
impl std::error::Error for StatFailed {}

use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};
fn number(n: &OsStr) -> io::Result<usize> {
    n.to_str()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| io::Error::other("invalid number"))
}
fn run(
    p: &Parsed<'_>,
    out: &mut impl Write,
    prog: &str,
    image: impl FnOnce(&Path) -> io::Result<std::fs::File>,
) -> io::Result<u8> {
    let (mut names, mut v2, mut scan, mut count) = (30, false, false, None);
    for o in &p.options {
        match o.name {
            "check" => scan = true,
            "namelength" => {
                let s = o.value.unwrap();
                names = number(s)?;
                if !matches!(names, 14 | 30) {
                    io::stderr().write_all(
                        &[
                            prog.as_bytes(),
                            b": unsupported name length: ",
                            s.as_bytes(),
                            b"\n",
                        ]
                        .concat(),
                    )?;
                    return Ok(8);
                }
            }
            "v2" => {
                writeln!(io::stderr(), "{prog}: -v is ambiguous, use '-2' instead")?;
                v2 = true
            }
            "version2" => v2 = true,
            "version1" => v2 = false,
            "inodes" => count = Some(number(o.value.unwrap())?),
            _ => unreachable!(),
        }
    }
    let [path, rest @ ..] = p.operands.as_slice() else {
        return Err(io::Error::other("missing image"));
    };
    if rest.len() > 1 {
        return Err(io::Error::other("extra operand"));
    }
    let mut f = image(Path::new(path))?;
    let blocks = if let Some(n) = rest.first() {
        number(n)?
    } else {
        (f.metadata()?.len() / 1024) as usize
    };
    let x = bu_minix::format(&mut f, blocks, v2, names, scan, count)?;
    writeln!(
        out,
        "{} inodes\n{} blocks\nFirstdatazone={} ({})\nZonesize=1024\nMaxsize={}\n",
        x.inodes,
        x.zones,
        x.first,
        x.first,
        x.max_size()
    )?;
    Ok(0)
}

#[test]
fn check_reads_before_formatting() {
    use std::fs::{self, OpenOptions};
    let path = std::env::temp_dir().join(format!("minix-scan-{}", std::process::id()));
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .unwrap();
    fs::remove_file(path).unwrap();
    file.set_len(65536).unwrap();
    let args = ["-vc".into(), "disk".into()];
    let parsed = bu_opt::getopt_native(OPTIONS, &args).unwrap();
    // A write-only descriptor permits formatting but fails the first scan read.
    let result = run(&parsed, &mut Vec::new(), "mkfs.minix", |_| Ok(file));
    assert!(result.is_err());
}
