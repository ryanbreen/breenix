#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};
const OPTIONS: &[Spec] = &[
    Spec::new("auto", Some('a'), Arg::Flag),
    Spec::new("repair", Some('r'), Arg::Flag),
    Spec::new("force", Some('f'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const HELP:&str="Usage: fsck.minix [-arf] IMAGE\nCheck MINIX v1 and v2 image files.\n  -a, --auto    Apply repairs without prompting\n  -r, --repair  Ask before each change on a terminal\n  -f, --force   Examine a clean filesystem too\n  -h, --help     Show this guide\n  -V, --version  Show the version\n";
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    execute(argv).into()
}
pub fn execute(argv: impl Iterator<Item = OsString>) -> u8 {
    let mut argv = argv;
    let prog = argv.next().unwrap_or_default();
    let diag = Diagnostics(if std::path::Path::new(&prog).ends_with("fsck-minix") {
        "fsck-minix"
    } else {
        "fsck.minix"
    });
    if let Err(e) = bu_sys::default_sigpipe() {
        diag.error(e, 8);
        return 8;
    }
    let args: Vec<_> = argv.collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => {
            diag.usage_os(&e, 8);
            return 8;
        }
    };
    for opt in &parsed.options {
        match opt.name {
            "help" => return u8::from(diag.help(HELP, 0) != ExitCode::SUCCESS),
            "version" => {
                return u8::from(diag.version(env!("CARGO_PKG_VERSION"), 0) != ExitCode::SUCCESS)
            }
            _ => {}
        }
    }
    let mut out = io::stdout().lock();
    match run(&parsed, &mut out).and_then(|code| {
        out.flush()?;
        Ok(code)
    }) {
        Ok(code) => code,
        Err(e) => {
            diag.error(e, 8);
            8
        }
    }
}

use bu_minix::{Layout, Repair};
use std::{io::IsTerminal, os::unix::ffi::OsStrExt, path::Path};
fn run(p: &Parsed<'_>, out: &mut impl Write) -> io::Result<u8> {
    let [path] = p.operands.as_slice() else {
        return Err(io::Error::other("expected one image"));
    };
    let has = |n| p.options.iter().any(|o| o.name == n);
    let repair = if has("auto") {
        Repair::Auto
    } else if has("repair") {
        Repair::Ask
    } else {
        Repair::Never
    };
    if repair == Repair::Ask && (!io::stdin().is_terminal() || !io::stdout().is_terminal()) {
        writeln!(
            io::stderr(),
            "fsck.minix from Wonderland {}\nneed terminal for interactive repairs",
            env!("CARGO_PKG_VERSION")
        )?;
        return Ok(8);
    }
    let mut f = bu_probe::image(Path::new(path), repair != Repair::Never)?;
    let x = Layout::read(&mut f)?;
    if has("force") {
        out.write_all(b"Forcing filesystem check on ")?;
        out.write_all(path.as_bytes())?;
        writeln!(out, ".")?;
    } else if x.clean {
        return Ok(0);
    } else {
        out.write_all(b"Filesystem on ")?;
        out.write_all(path.as_bytes())?;
        writeln!(out, " is dirty, needs checking.")?;
    }
    bu_minix::check(&mut f, repair, out)
}
