#![forbid(unsafe_code)]
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

use bu_diag::Diagnostics;
const HELP:&str="Usage: mkfs [-V] [-t TYPE] [OPTIONS] IMAGE [BLOCKS]\n  -t, --type TYPE  Select mkfs.TYPE (default ext2)\n  -V, --verbose    Show the command. Twice prints it without running it.\nFilesystem options follow the type. Only regular image files are accepted.\n  -h, --help     Show this guide\n      --version  Show the version\n";
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("mkfs");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    match args.first().map(|s| s.as_encoded_bytes()) {
        Some(b"--help" | b"-h") => return diag.help(HELP, 0),
        Some(b"--version") => return diag.version(env!("CARGO_PKG_VERSION"), 0),
        _ => {}
    }
    let mut out = io::stdout().lock();
    match run(&args, &mut out).and_then(|code| {
        out.flush()?;
        Ok(code)
    }) {
        Ok(code) => ExitCode::from(code),
        Err(e) => diag.error(e, 1),
    }
}

use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path, process::Command};
/// Whether a file named `tool` is in a directory of PATH.
fn on_path(tool: &OsStr) -> bool {
    std::env::var_os("PATH").is_some_and(|dirs| {
        dirs.as_bytes()
            .split(|&b| b == b':')
            .map(|dir| if dir.is_empty() { b".".as_slice() } else { dir })
            .any(|dir| Path::new(OsStr::from_bytes(dir)).join(tool).is_file())
    })
}
fn run(args: &[OsString], out: &mut impl Write) -> io::Result<u8> {
    let mut kind = OsStr::new("ext2");
    let mut verbose = 0;
    let mut words = args.iter().peekable();
    while let Some(word) = words.peek() {
        match word.as_bytes() {
            b"-t" | b"--type" => {
                words.next();
                kind = words
                    .next()
                    .ok_or_else(|| io::Error::other("missing filesystem type"))?
            }
            b"-V" | b"--verbose" => {
                verbose += 1;
                words.next();
            }
            b"-VV" => {
                verbose += 2;
                words.next();
            }
            b"--" => {
                words.next();
                break;
            }
            s if s.starts_with(b"-t") || s.starts_with(b"--type=") => {
                kind = OsStr::from_bytes(&s[if s[1] == b't' { 2 } else { 7 }..]);
                words.next();
            }
            _ => break,
        }
    }
    let mut tool = OsString::from("mkfs.");
    tool.push(kind);
    if !matches!(kind.as_bytes(), b"minix" | b"ext2" | b"fat" | b"vfat") {
        // With no helper of that name to run, report it as the reference
        // does (case bad-type). A helper outside the four image formats
        // above is still refused rather than run on the operand.
        if !on_path(&tool) {
            let line = [
                b"mkfs: failed to execute " as &[u8],
                tool.as_bytes(),
                b": No such file or directory\n",
            ];
            io::stderr().write_all(&line.concat())?;
            return Ok(1);
        }
        return Err(io::Error::other("unsupported filesystem type"));
    }
    let rest = words.cloned().collect::<Vec<_>>();
    if rest.is_empty() {
        return Err(io::Error::other("missing image"));
    }
    if verbose != 0 {
        writeln!(out, "mkfs from Wonderland {}", env!("CARGO_PKG_VERSION"))?;
        for word in std::iter::once(&tool).chain(&rest) {
            out.write_all(word.as_bytes())?;
            out.write_all(b" ")?
        }
        writeln!(out)?;
        out.flush()?;
        if verbose > 1 {
            return Ok(0);
        }
    }
    if kind == "minix" {
        return Ok(
            if mkfs_minix::main(std::iter::once(tool).chain(rest)) == ExitCode::SUCCESS {
                0
            } else {
                8
            },
        );
    }
    // Consume option values before locating the image, even for numeric labels.
    let mut operands = rest.as_slice();
    while let [flag, tail @ ..] = operands {
        let takes_value = match (kind.as_bytes(), flag.as_bytes()) {
            (b"ext2", b"-L" | b"-b" | b"-i" | b"-I" | b"-m" | b"-N" | b"-O" | b"-U")
            | (b"fat" | b"vfat", b"-F" | b"-n" | b"-i" | b"-s" | b"-S") => true,
            (_, b"-c" | b"-v") | (b"ext2", b"-F" | b"-q") => false,
            (_, s) if s.starts_with(b"-") => {
                return Err(io::Error::other("unsupported helper option"))
            }
            _ => break,
        };
        operands = tail
            .get(usize::from(takes_value)..)
            .ok_or_else(|| io::Error::other("missing option value"))?;
    }
    let path = match operands {
        [path] => path,
        [path, count] if !count.is_empty() && count.as_bytes().iter().all(u8::is_ascii_digit) => {
            path
        }
        _ => {
            return Err(io::Error::other(
                "expected an image and optional block count",
            ))
        }
    };
    bu_probe::image(Path::new(path), false)?;
    Ok(Command::new(tool)
        .args(&rest[..rest.len() - operands.len()])
        .arg("--")
        .args(operands)
        .status()?
        .code()
        .unwrap_or(1) as u8)
}
