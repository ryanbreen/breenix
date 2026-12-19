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
    Spec::new("sysroot", None, Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const HELP: &str = "Usage: findfs [--sysroot DIR] UUID=value | LABEL=value
Print the first matching device path.
  --sysroot DIR   Look under an alternate proc and device tree
  -h, --help       Show this guide
  -V, --version    Show the version
";

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("findfs");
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

fn run(p: &Parsed<'_>, out: &mut impl Write) -> io::Result<u8> {
    let [tag] = p.operands.as_slice() else {
        return Ok(2);
    };
    let root = p
        .options
        .iter()
        .rev()
        .find_map(|o| o.value)
        .unwrap_or(OsStr::new("/"));
    if let Some(path) = bu_probe::devices::resolve(Path::new(root), tag)? {
        out.write_all(path.as_os_str().as_bytes())?;
        writeln!(out)?;
        Ok(0)
    } else {
        io::stderr().write_all(
            &[
                b"findfs: unable to resolve '" as &[u8],
                tag.as_bytes(),
                b"'\n",
            ]
            .concat(),
        )?;
        Ok(1)
    }
}
