#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::ExitCode,
};
const OPTIONS: &[Spec] = &[
    Spec::new("getsize64", None, Arg::Flag),
    Spec::new("getss", None, Arg::Flag),
    Spec::new("setro", None, Arg::Flag),
    Spec::new("rereadpt", None, Arg::Flag),
    Spec::new("report", None, Arg::Flag),
    Spec::new("getro", None, Arg::Flag),
    Spec::new("getsz", None, Arg::Flag),
    Spec::new("getbsz", None, Arg::Flag),
    Spec::new("getra", None, Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const HELP: &str = "Usage: blockdev COMMAND ... DEVICE ... | --report [DEVICE ...]
  --getsize64      Print capacity in bytes
  --getsz          Print capacity in 512-byte units
  --getss          Print logical sector size
  --getbsz         Print kernel block size
  --getra          Print read-ahead in sectors
  --getro          Print the read-only flag
  --setro          Request read-only access
  --rereadpt       Refresh the partition table
  --report         Show geometry and flags
  -h, --help       Show this guide
  -V, --version    Show the version
";

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("blockdev");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let p = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for o in &p.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    let mut out = io::stdout().lock();
    match run(&p, &mut out).and_then(|code| {
        out.flush()?;
        Ok(code)
    }) {
        Ok(code) => ExitCode::from(code),
        Err(e) => diag.error(e, 1),
    }
}

use bu_sys::disk::Block;
use std::{
    fs::File,
    os::{fd::AsFd, unix::fs::FileTypeExt},
};
fn request(name: &str) -> (Block, &'static str) {
    match name {
        "getsize64" | "getsz" => (Block::Size, "BLKGETSIZE64"),
        "getss" => (Block::Sector, "BLKSSZGET"),
        "getro" => (Block::ReadOnly, "BLKROGET"),
        "getbsz" => (Block::BlockSize, "BLKBSZGET"),
        "getra" => (Block::ReadAhead, "BLKRAGET"),
        "setro" => (Block::SetReadOnly, "BLKROSET"),
        "rereadpt" => (Block::Reread, "BLKRRPART"),
        _ => unreachable!(),
    }
}
fn report(path: &OsStr, f: &File, out: &mut impl Write) -> io::Result<()> {
    let size = Block::Size.apply(f.as_fd())?;
    let sector = Block::Sector.apply(f.as_fd())?;
    let attr = |r: Block| {
        r.apply(f.as_fd())
            .map(|v| v.to_string())
            .unwrap_or_else(|_| "-".into())
    };
    let ro = match Block::ReadOnly.apply(f.as_fd()) {
        Ok(0) => "rw",
        Ok(_) => "ro",
        Err(_) => "--",
    };
    let name = Path::new(path)
        .file_name()
        .ok_or_else(|| io::Error::other("missing device name"))?;
    let start =
        bu_probe::devices::read(&Path::new("/sys/class/block").join(name).join("start"), 64)
            .and_then(|v| bu_probe::devices::number(&v))
            .unwrap_or(0);
    write!(
        out,
        "{ro} {:>5} {:>5} {:>5} {:>15} {:>15}   ",
        attr(Block::ReadAhead),
        sector,
        attr(Block::BlockSize),
        start,
        size
    )?;
    out.write_all(path.as_bytes())?;
    writeln!(out)
}
fn run(p: &Parsed<'_>, out: &mut impl Write) -> io::Result<u8> {
    let reporting = p.options.iter().any(|o| o.name == "report");
    let mut paths: Vec<_> = p.operands.iter().map(std::path::PathBuf::from).collect();
    if reporting {
        if p.options.len() != 1 {
            return Err(io::Error::other("unexpected command with --report"));
        }
        writeln!(
            out,
            "RO    RA   SSZ   BSZ        StartSec            Size   Device"
        )?;
        if paths.is_empty() {
            paths = bu_probe::devices::list(Path::new("/"))?
                .iter()
                .map(|d| d.path(Path::new("/")))
                .collect();
        }
    } else if paths.is_empty() || p.options.is_empty() {
        return Err(io::Error::other("expected a command and device"));
    }
    let mut failed = false;
    for path in paths {
        let f = match File::open(&path) {
            Ok(f) => f,
            Err(e) => {
                Diagnostics("blockdev").operand(&path, bu_diag::file_error(&e));
                failed = true;
                continue;
            }
        };
        let block = f.metadata()?.file_type().is_block_device();
        if reporting {
            if !block || report(path.as_os_str(), &f, out).is_err() {
                io::stderr().write_all(
                    &[
                        b"blockdev: ioctl error on " as &[u8],
                        path.as_os_str().as_bytes(),
                        b"\n",
                    ]
                    .concat(),
                )?;
                failed = true;
            }
            continue;
        }
        for o in &p.options {
            let (op, label) = request(o.name);
            let result = if block {
                op.apply(f.as_fd())
            } else {
                Err(io::Error::from_raw_os_error(25))
            };
            match result {
                Ok(_) if matches!(op, Block::SetReadOnly | Block::Reread) => {}
                Ok(v) => writeln!(out, "{}", if o.name == "getsz" { v / 512 } else { v })?,
                Err(e) => {
                    let msg = if e.raw_os_error() == Some(25) {
                        "Inappropriate ioctl for device".into()
                    } else {
                        bu_diag::file_error(&e)
                    };
                    writeln!(io::stderr(), "blockdev: ioctl error on {label}: {msg}")?;
                    failed = true;
                    break;
                }
            }
        }
    }
    Ok(u8::from(failed))
}
