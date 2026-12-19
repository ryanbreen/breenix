//! gzexe(1) — compress executables in place.
#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::process::ExitCode;
const HELP: &str = r#"Usage: gzexe [-d] FILE...
Save each original under its name with a trailing tilde. The replacement
uses sh, mktemp, tail, gzip, chmod, and rm to run a private copy on demand.
Use a trusted PATH. Do not compress those dependencies or privileged files.
  -d  Restore the executable from the embedded gzip stream.
  --help  Show usage    --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::short_only("d", 'd'),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("gzexe");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }

    if parsed.operands.is_empty() {
        return diag.usage("missing file operand", 1);
    }
    let mut failed = false;
    for name in parsed.operands {
        if let Err(e) = convert(Path::new(name), !parsed.options.is_empty()) {
            failed = true;
            if e.kind() == io::ErrorKind::InvalidData {
                let mut err = io::stderr().lock();
                let _ = err
                    .write_all(b"\ngzip: stdin: unexpected end of file\ngzexe: ")
                    .and_then(|_| err.write_all(name.as_bytes()))
                    .and_then(|_| writeln!(err, " probably not in gzexe format, file unchanged."));
            } else {
                diag.operand(name, bu_diag::file_error(&e));
            }
        }
    }
    ExitCode::from(u8::from(failed))
}
use bu_flate::{Format, Work};
use std::{
    fs,
    io::{self, BufReader, Read, Seek, SeekFrom, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt},
    },
    path::Path,
};

// The compressed bytes follow the exit statement. Keep the script
// independent of the original path so the file can be moved safely.
const LOADER: &str = r#"#!/bin/sh
saved=$(umask) || exit 1
umask 077
dir=$(mktemp -d "${TMPDIR:-/tmp}/gzexe.XXXXXXXXXX") || exit 1
trap 'rm -rf "$dir"' 0
trap 'exit 1' HUP INT TERM
program="$dir/${0##*/}"
tail -n +START < "$0" | gzip -dc > "$program" || exit 1
chmod 700 "$program" || exit 1
umask "$saved" || exit 1
"$program" "$@"
exit $?
"#;

fn convert(path: &Path, decode: bool) -> io::Result<()> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.mode() & 0o111 == 0 || meta.mode() & 0o6000 != 0 || meta.nlink() != 1
    {
        return Err(io::Error::other(
            "requires an unprivileged executable with one link",
        ));
    }
    if !decode
        && matches!(
            path.file_name().unwrap_or_default().as_bytes(),
            b"gzip" | b"sh" | b"tail" | b"chmod" | b"mktemp" | b"rm" | b"gzexe"
        )
    {
        return Err(io::Error::other("required by the loader"));
    }
    let mut input = BufReader::new(fs::File::open(path)?);
    let mut prefix = [0; 2];
    let script = meta.len() >= 2 && {
        input.read_exact(&mut prefix)?;
        prefix == *b"#!"
    };
    // Scan scripts for a gzip header without retaining the loader or payload.
    let mut start = None;
    if script {
        let mut window = [0, 0, b'#', b'!'];
        for (i, byte) in input.by_ref().bytes().enumerate() {
            window.rotate_left(1);
            window[3] = byte?;
            if window[1..] == [31, 139, 8] {
                if !decode {
                    return Err(io::Error::other("already compressed"));
                }
                if window[0] == b'\n' {
                    start = Some(i as u64);
                }
                break;
            }
        }
    }
    let (tmp, mut file) =
        bu_sys::ScratchFile::create(path.with_file_name(format!(".gzexe-{}", std::process::id())))?;
    if decode {
        let offset = start.ok_or(io::ErrorKind::InvalidData)?;
        input.seek(SeekFrom::Start(offset))?;
        bu_flate::decode(&mut input, &mut file, Format::Gzip, &mut Work::default())?;
    } else {
        input.rewind()?;
        let loader = LOADER.replace("START", &(LOADER.lines().count() + 1).to_string());
        file.write_all(loader.as_bytes())?;
        let stats = bu_flate::encode(&mut input, &mut file, Format::Gzip, 9, None, 0)?;
        let payload = file.metadata()?.len() - loader.len() as u64 - stats.header - 8;
        let saved = if stats.size == 0 {
            0.0
        } else {
            100.0 * (1.0 - payload as f64 / stats.size as f64)
        };
        let mut err = io::stderr().lock();
        err.write_all(path.as_os_str().as_bytes())?;
        writeln!(err, ":\t{saved:.1}% -- replaced with stdout")?;
    }
    file.flush()?;
    let created = file.metadata()?;
    if created.uid() != meta.uid() || created.gid() != meta.gid() {
        std::os::unix::fs::fchown(&file, Some(meta.uid()), Some(meta.gid()))?;
    }
    file.set_permissions(fs::Permissions::from_mode(meta.mode() & 0o777))?;
    file.set_modified(meta.modified()?)?;
    let mut backup = path.as_os_str().to_owned();
    backup.push("~");
    let original = path.with_file_name(format!(".gzexe-save-{}", std::process::id()));
    fs::hard_link(path, &original)?;
    if let Err(e) = fs::rename(&original, &backup) {
        let _ = fs::remove_file(original);
        return Err(e);
    }
    fs::rename(tmp.path(), path)
}
