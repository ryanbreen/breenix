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
    // The reference heads its fatal errors with its banner (fsck suite cases
    // missing, missing-bytes, and bad-magic).
    let fatal = |message: &[&[u8]]| -> io::Result<u8> {
        let mut line =
            format!("fsck.minix from Wonderland {}\n", env!("CARGO_PKG_VERSION")).into_bytes();
        message.iter().for_each(|part| line.extend_from_slice(part));
        line.push(b'\n');
        io::stderr().write_all(&line)?;
        Ok(8)
    };
    let mut f = match bu_probe::image(Path::new(path), repair != Repair::Never) {
        Ok(f) => f,
        Err(e) if e.raw_os_error().is_some() => {
            let reason = bu_diag::file_error(&e);
            return fatal(&[b"cannot open ", path.as_bytes(), b": ", reason.as_bytes()]);
        }
        Err(e) => return Err(e),
    };
    if !minix_magic(&mut f)? {
        return fatal(&[b"bad magic number in super-block"]);
    }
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

/// Whether the superblock (block 1) carries one of the four MINIX v1 and v2
/// magic numbers. An image too short to hold it counts as having it, so
/// `Layout::read` reports the short image.
fn minix_magic(f: &mut (impl io::Read + io::Seek)) -> io::Result<bool> {
    let mut magic = [0; 2];
    f.seek(io::SeekFrom::Start(1024 + 16))?;
    match f.read_exact(&mut magic) {
        Ok(()) => Ok(matches!(
            u16::from_le_bytes(magic),
            0x137f | 0x138f | 0x2468 | 0x2478
        )),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(true),
        Err(e) => Err(e),
    }
}

#[test]
fn magic_is_read_from_the_superblock() {
    let mut image = vec![0u8; 2048];
    assert!(!minix_magic(&mut io::Cursor::new(&image)).unwrap());
    image[1024 + 16..1024 + 18].copy_from_slice(&0x138fu16.to_le_bytes());
    assert!(minix_magic(&mut io::Cursor::new(&image)).unwrap());
    assert!(minix_magic(&mut io::Cursor::new(&image[..1030])).unwrap());
}
