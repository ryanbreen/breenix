use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    process::ExitCode,
};

const OPT: &[Spec] = &[
    Spec::new("newfile", Some('n'), Arg::Flag),
    Spec::new("oldfile", Some('o'), Arg::Flag),
    Spec::new("keepdate", Some('k'), Arg::Flag),
    Spec::new("quiet", Some('q'), Arg::Flag),
    Spec::new("force", Some('f'), Arg::Flag),
    Spec::new("safe", Some('s'), Arg::Flag),
    Spec::new("keep-bom", Some('b'), Arg::Flag),
    Spec::new("remove-bom", Some('r'), Arg::Flag),
    Spec::new("add-bom", Some('m'), Arg::Flag),
    Spec::new("newline", Some('l'), Arg::Flag),
    Spec::new("add-eol", Some('e'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

struct Mode {
    dos: bool,
    keep: bool,
    quiet: bool,
    force: bool,
    bom: bool,
    add: bool,
    double: bool,
    eol: bool,
}

impl Mode {
    fn convert(&self, input: impl Read, out: &mut impl Write, file: bool) -> io::Result<()> {
        let mut bytes = BufReader::new(input).bytes();
        let mut start = Vec::new();
        for &expected in b"\xef\xbb\xbf" {
            let Some(b) = bytes.next().transpose()? else {
                break;
            };
            start.push(b);
            if b != expected {
                break;
            }
        }
        let bom = start == b"\xef\xbb\xbf";
        if self.add || (bom && self.bom) {
            out.write_all(b"\xef\xbb\xbf")?
        }
        if bom {
            start.clear()
        }
        let mut cr = false;
        let mut ended = true;
        let nl: &[u8] = if self.dos { b"\r\n" } else { b"\n" };
        for byte in start.into_iter().map(Ok).chain(bytes) {
            let b = byte?;
            if file && !self.force && matches!(b,0..=6|14..=26|28..=31) {
                return Err(io::Error::other("binary file skipped"));
            }
            if b == b'\n' {
                out.write_all(nl)?;
                if self.double && self.dos != cr {
                    out.write_all(nl)?
                }
                cr = false;
                ended = true;
            } else {
                if cr {
                    out.write_all(b"\r")?
                }
                cr = b == b'\r';
                if !cr {
                    out.write_all(&[b])?
                }
                ended = false
            }
        }
        if cr {
            out.write_all(b"\r")?
        }
        if self.eol && !ended {
            out.write_all(nl)?
        }
        Ok(())
    }
    fn file(&self, src: &Path, dst: &Path) -> io::Result<()> {
        let meta = src.symlink_metadata()?;
        if !meta.is_file() {
            return Err(io::Error::other("not a regular file"));
        }
        if dst.symlink_metadata().is_ok_and(|m| !m.is_file()) {
            return Err(io::Error::other("not a regular output file"));
        }
        let input = File::open(src)?;
        let tmp = dst.with_file_name(format!(".d2u-{}", std::process::id()));
        if tmp == dst {
            return Err(io::Error::other(
                "output name conflicts with temporary file",
            ));
        }
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let result = (|| {
            bu_io::buffered(&mut f, |out| self.convert(input, out, true))?;
            let mut permissions = meta.mode() & 0o777;
            if src == dst {
                let new = f.metadata()?;
                if new.uid() != meta.uid() || new.gid() != meta.gid() {
                    return Err(io::Error::other("cannot preserve ownership"));
                }
            } else {
                let mask = bu_sys::replace_umask(0o777);
                bu_sys::replace_umask(mask);
                permissions &= !mask;
            }
            f.set_permissions(fs::Permissions::from_mode(permissions))?;
            if self.keep {
                bu_sys::set_file_times(
                    &tmp,
                    (meta.atime(), meta.atime_nsec()),
                    (meta.mtime(), meta.mtime_nsec()),
                    false,
                )?
            }
            drop(f);
            fs::rename(&tmp, dst)
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
}

pub fn run(name: &str) -> ExitCode {
    let d = Diagnostics(name);
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    let dos = name == "unix2dos";
    let mut mode = Mode {
        dos,
        keep: false,
        quiet: false,
        force: false,
        bom: dos,
        add: false,
        double: false,
        eol: false,
    };
    let mut pair = false;
    let help = format!(
        "Usage: {name} [-kq] [FILE...] | -n INPUT OUTPUT ...
Convert line endings in place, in file pairs (-n) or as a filter.
-k preserves dates, -q silences messages, -f allows binary data.
-b retains a UTF-8 BOM, -r removes it, -m adds it, -e completes the last line.
"
    );
    // All options are flags. Parse each word in place so a later -n or -o
    // cannot reinterpret earlier paths. Validate every pair before writing.
    let mut files = Vec::new();
    let mut pending = None;
    let mut literal = false;
    for arg in &args {
        if !literal && arg == "--" {
            literal = true;
            continue;
        }
        if literal || !arg.as_encoded_bytes().starts_with(b"-") || arg == "-" {
            let path = Path::new(arg);
            if let Some(src) = pending.take() {
                files.push((src, path, true));
            } else if pair {
                pending = Some(path);
            } else {
                files.push((path, path, false));
            }
            continue;
        }
        let parsed = match bu_opt::parse(OPT, std::slice::from_ref(arg), false) {
            Ok(p) => p,
            Err(e) => return d.usage(e, 1),
        };
        for o in parsed.options {
            if pending.is_some() && matches!(o.name, "oldfile" | "newfile") {
                return d.error("target file not specified in new-file mode", 1);
            }
            match o.name {
                "help" => return d.help(&help, 0),
                "version" => return d.version(env!("CARGO_PKG_VERSION"), 0),
                "newfile" => pair = true,
                "oldfile" => pair = false,
                "keepdate" => mode.keep = true,
                "quiet" => mode.quiet = true,
                "force" => mode.force = true,
                "safe" => mode.force = false,
                "keep-bom" => mode.bom = true,
                "remove-bom" => mode.bom = false,
                "add-bom" => mode.add = true,
                "newline" => mode.double = true,
                "add-eol" => mode.eol = true,
                _ => unreachable!(),
            }
        }
    }
    if let Err(e) = bu_sys::default_sigpipe() {
        return d.error(e, 1);
    }
    if pending.is_some() || (pair && files.is_empty()) {
        return d.error("target file not specified in new-file mode", 1);
    }
    if files.is_empty() {
        return d.finish(
            bu_io::stdout(|out| mode.convert(io::stdin().lock(), out, false)),
            0,
        );
    }
    let mut status = ExitCode::SUCCESS;
    for (src, dst, pair) in files {
        if !mode.quiet {
            eprintln!(
                "{name}: converting file {}{} to {} format...",
                src.display(),
                if pair {
                    format!(" to file {}", dst.display())
                } else {
                    String::new()
                },
                if dos { "DOS" } else { "Unix" }
            )
        }
        if let Err(e) = mode.file(src, dst) {
            if !mode.quiet {
                status = d.operand(&src.to_string_lossy(), e)
            } else {
                status = ExitCode::FAILURE
            }
        }
    }
    status
}
