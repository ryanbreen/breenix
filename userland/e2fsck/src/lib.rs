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
const HELP: &str = "Usage: e2fsck [-f] [-n|-p|-y] IMAGE
Check a classic ext2 image. Without a repair mode, ask before changes.
  -f       Inspect even a clean filesystem
  -n       Read only and decline repairs
  -p       Apply safe repairs without questions
  -y       Accept proposed repairs
  --help   Show this guide
  --version Show the package version
";
const OPTIONS: &[Spec] = &[
    Spec::new("f", Some('f'), Arg::Flag),
    Spec::new("n", Some('n'), Arg::Flag),
    Spec::new("p", Some('p'), Arg::Flag),
    Spec::new("y", Some('y'), Arg::Flag),
    Spec::new("a", Some('a'), Arg::Flag),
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
        .unwrap_or("e2fsck");
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 8);
    }
    let args: Vec<_> = argv.collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 8),
    };
    if parsed.options.iter().any(|o| o.name == "version") {
        return diag.version(version, 0);
    }
    if parsed.options.iter().any(|o| o.name == "help") {
        return diag.help(&HELP.replacen("e2fsck", name, 1), 0);
    }
    let mut out = io::stdout().lock();
    match run(&parsed, &mut out, name).and_then(|code| {
        out.flush()?;
        Ok(code)
    }) {
        Ok(code) => ExitCode::from(code),
        Err(e) => diag.error(e, 8),
    }
}

use bu_ext2::Mode;
use std::io::{IsTerminal, Read};
fn run(p: &Parsed<'_>, out: &mut impl Write, _name: &str) -> Result<u8> {
    let mut force = false;
    let mut mode = Mode::Ask;
    for o in &p.options {
        let new = match o.name {
            "f" => {
                force = true;
                continue;
            }
            "n" => Mode::Read,
            "y" => Mode::Yes,
            "p" | "a" => Mode::Preen,
            _ => unreachable!(),
        };
        if mode != Mode::Ask && mode != new {
            return Err(Error::other("only one of -p, -n, and -y may be specified"));
        }
        mode = new;
    }
    let [path] = p.operands.as_slice() else {
        return Ok(16);
    };
    let mut f = bu_probe::image(Path::new(path), mode != Mode::Read)?;
    if mode != Mode::Preen {
        writeln!(io::stderr(), "e2fsck 1.47.2 (1-Jan-2025)")?
    }
    if mode == Mode::Ask && !io::stdin().is_terminal() {
        return Err(Error::other("need terminal for interactive repairs"));
    }
    let now = std::env::var("E2FSCK_TIME")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as usize
        });
    let r = match bu_ext2::check(&mut f, force, mode, now, |msg| {
        write!(out, "{msg}? ")?;
        out.flush()?;
        let mut yes = false;
        for (i, b) in io::stdin().lock().bytes().enumerate() {
            let b = b?;
            if i == 0 {
                yes = matches!(b, b'y' | b'Y')
            }
            if b == b'\n' {
                break;
            }
        }
        Ok(yes)
    }) {
        Ok(r) => r,
        Err(e) if e.kind() == io::ErrorKind::Other => {
            writeln!(io::stderr(), "{e}")?;
            return Ok(4);
        }
        Err(e) => return Err(e),
    };
    for problem in &r.problems {
        writeln!(
            out,
            "{problem}? {}",
            if mode == Mode::Read { "no" } else { "yes" }
        )?;
    }
    if mode == Mode::Preen && !r.lost {
        if let Some((before, after)) = r.counts {
            writeln!(out, "Free blocks count wrong ({before}, counted={after}).")?
        }
    }
    let stats = r.stats;
    let prefix = |out: &mut dyn Write| -> Result<()> {
        out.write_all(if r.label.is_empty() {
            path.as_bytes()
        } else {
            &r.label
        })?;
        write!(out, ": ")
    };
    if mode == Mode::Preen && r.lost {
        prefix(out)?;
        writeln!(out, "/lost+found not found.  CREATED.")?
    }
    if !r.skipped && mode != Mode::Preen {
        writeln!(out,"Pass 1: Checking inodes, blocks, and sizes\nPass 2: Checking directory structure\nPass 3: Checking directory connectivity")?;
        if r.lost && mode == Mode::Yes {
            writeln!(out, "/lost+found not found.  Create? yes\n")?
        }
        writeln!(
            out,
            "Pass 4: Checking reference counts\nPass 5: Checking group summary information"
        )?;
        if let Some((before, after)) = r.counts {
            writeln!(out, "Free blocks count wrong ({before}, counted={after}).")?;
            if mode != Mode::Ask {
                writeln!(
                    out,
                    "Fix? {}\n",
                    if mode == Mode::Read { "no" } else { "yes" }
                )?
            }
        }
        if r.modified {
            writeln!(out)?;
            prefix(out)?;
            writeln!(out, "***** FILE SYSTEM WAS MODIFIED *****")?
        }
    }
    prefix(out)?;
    let files = stats.inodes.saturating_sub(stats.unused);
    if r.skipped {
        write!(out, "clean, ")?
    }
    write!(out, "{files}/{} files", stats.inodes)?;
    if !r.skipped {
        write!(
            out,
            " ({:.1}% non-contiguous)",
            100. * r.fragmented as f64 / files.max(1) as f64
        )?
    }
    writeln!(
        out,
        ", {}/{} blocks",
        stats.blocks.saturating_sub(stats.free),
        stats.blocks
    )?;
    Ok(if r.errors { 4 } else { u8::from(r.modified) })
}
