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
    Spec::new("summary", Some('s'), Arg::Flag),
    Spec::new("dry-run", Some('d'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const HELP: &str = "Usage: partprobe [-ds] [DEVICE ...]
Tell the kernel to refresh partition tables. Image files are read only.
  -s, --summary    Print the table type and partition numbers
  -d, --dry-run    Leave the kernel table unchanged
  -h, --help       Show this guide
  -V, --version    Show the version
";

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("partprobe");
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
fn inspect(path: &OsStr, summary: bool, dry: bool, out: &mut impl Write) -> io::Result<()> {
    let mut f = File::open(path)?;
    let ty = f.metadata()?.file_type();
    if !ty.is_file() && !ty.is_block_device() {
        return Err(io::Error::other("expected an image or block device"));
    }
    let table = bu_part::Table::load(&mut f)?;
    if ty.is_block_device() && !dry {
        Block::Reread.apply(f.as_fd())?;
    }
    if let Some(table) = table.filter(|_| summary) {
        out.write_all(std::fs::canonicalize(path)?.as_os_str().as_bytes())?;
        write!(
            out,
            ": {} partitions",
            if table.gpt { "gpt" } else { "msdos" }
        )?;
        for (i, _) in table.parts() {
            write!(out, " {i}")?;
        }
        writeln!(out)?;
    }
    Ok(())
}
fn run(p: &Parsed<'_>, out: &mut impl Write) -> io::Result<u8> {
    let summary = p.options.iter().any(|o| o.name == "summary");
    let dry = p.options.iter().any(|o| o.name == "dry-run");
    let root = Path::new("/");
    let mut paths: Vec<_> = p.operands.iter().map(std::path::PathBuf::from).collect();
    if paths.is_empty() {
        for dev in bu_probe::devices::list(root)? {
            if root
                .join("sys/class/block")
                .join(&dev.name)
                .join("partition")
                .exists()
            {
                continue;
            }
            paths.push(dev.path(root));
        }
    }
    let mut failed = false;
    for path in paths {
        // The reference reports a device it cannot stat in its own form.
        if let Err(e) = std::fs::metadata(&path) {
            failed = true;
            io::stderr().write_all(
                &[
                    b"Error: Could not stat device " as &[u8],
                    path.as_os_str().as_bytes(),
                    b" - ",
                    bu_diag::file_error(&e).as_bytes(),
                    b".\n",
                ]
                .concat(),
            )?;
            continue;
        }
        if let Err(e) = inspect(path.as_os_str(), summary, dry, out) {
            failed = true;
            Diagnostics("partprobe").operand(path, bu_diag::file_error(&e));
        }
    }
    Ok(u8::from(failed))
}
