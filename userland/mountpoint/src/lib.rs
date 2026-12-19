#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};
const OPTIONS: &[Spec] = &[
    Spec::new("fs-devno", Some('d'), Arg::Flag),
    Spec::new("quiet", Some('q'), Arg::Flag),
    Spec::new("devno", Some('x'), Arg::Flag),
    Spec::new("nofollow", None, Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const HELP:&str="Usage: mountpoint [-qdx] [--nofollow] PATH\nTest whether PATH starts a mounted filesystem.\n  -q, --quiet     Suppress messages\n  -d, --fs-devno  Print the mounted major and minor numbers\n  -x, --devno     Print the device number of a block node\n  --nofollow      Reject a final symbolic link\n  -h, --help     Show this guide\n  -V, --version  Show the version\n";
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("mountpoint");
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

use std::{
    fs,
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, MetadataExt},
    },
    path::Path,
};
fn run(p: &Parsed<'_>, out: &mut impl Write) -> io::Result<u8> {
    let [name] = p.operands.as_slice() else {
        return Err(io::Error::other("expected one path"));
    };
    let has = |n| p.options.iter().any(|o| o.name == n);
    if has("devno") && has("fs-devno") {
        return Err(io::Error::other("conflicting device options"));
    }
    let path = Path::new(name);
    let lookup = || {
        if has("nofollow") && fs::symlink_metadata(path)?.is_symlink() {
            return Ok(None);
        }
        if has("devno") {
            let meta = fs::metadata(path)?;
            if !meta.file_type().is_block_device() {
                return Err(io::Error::other("not a block device"));
            }
            return Ok(Some(bu_mount::device(meta.rdev())));
        }
        bu_mount::mounted(path)
    };
    let dev = match lookup() {
        Ok(dev) => dev,
        Err(e) => {
            if !has("quiet") {
                io::stderr().write_all(
                    &[
                        b"mountpoint: " as &[u8],
                        name.as_bytes(),
                        b": ",
                        bu_diag::file_error(&e).as_bytes(),
                        b"\n",
                    ]
                    .concat(),
                )?
            }
            return Ok(1);
        }
    };
    if !has("quiet") {
        if let Some((major, minor)) = dev.filter(|_| has("devno") || has("fs-devno")) {
            writeln!(out, "{major}:{minor}")?
        } else {
            out.write_all(name.as_bytes())?;
            out.write_all(if dev.is_some() {
                b" is a mountpoint\n"
            } else {
                b" is not a mountpoint\n"
            })?
        }
    }
    Ok(if dev.is_some() { 0 } else { 32 })
}
