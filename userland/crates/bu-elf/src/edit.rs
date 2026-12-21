//! The three ELF editors validate the entire new image before publishing.
use crate::{Elf, Section};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{Error, Read, Result, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{fchown, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::Path,
    process::ExitCode,
};
mod args;
mod header;
mod rewrite;
use args::Args;
fn bad(s: &str) -> Error {
    Error::new(std::io::ErrorKind::InvalidData, s.to_owned())
}
fn word(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes[..4].try_into().unwrap())
}
fn number(bytes: &[u8]) -> Result<u64> {
    let s = std::str::from_utf8(bytes).map_err(|_| bad("invalid number"))?;
    let (value, radix) = if let Some(hex) = s.strip_prefix("0x") {
        (hex, 16)
    } else if s.starts_with('0') {
        (s, 8)
    } else {
        (s, 10)
    };
    u64::from_str_radix(value, radix).map_err(|_| bad("invalid number"))
}
fn path(bytes: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(bytes))
}

fn publish(
    target: &Path,
    write: impl FnOnce(&mut fs::File) -> Result<()>,
    meta: &fs::Metadata,
    preserve: bool,
    in_place: bool,
) -> Result<()> {
    let resolved;
    let dest = if target.is_symlink() {
        resolved = target.canonicalize()?;
        &resolved
    } else {
        target
    };
    if dest.exists() && !dest.is_file() {
        return Err(bad("output is not a regular file"));
    }
    let temp = dest.with_file_name(format!(".elf-edit-{}", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temp)?;
    let result = (|| {
        write(&mut file)?;

        if preserve {
            file.set_times(
                fs::FileTimes::new()
                    .set_modified(meta.modified()?)
                    .set_accessed(meta.accessed()?),
            )?
        }
        let mut mode = meta.mode() & 0o777;
        if in_place {
            let staged = file.metadata()?;
            if (staged.uid(), staged.gid()) != (meta.uid(), meta.gid()) {
                fchown(&file, Some(meta.uid()), Some(meta.gid()))?;
            }
            // Restore special bits only after writes and ownership changes.
            mode = meta.mode() & 0o7777;
        }
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        if in_place && file.metadata()?.mode() & 0o7777 != mode {
            return Err(bad("could not preserve mode"));
        }
        drop(file);
        fs::rename(&temp, dest)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn process(cmd: &str, args: &Args, input: &[u8], dest: &[u8]) -> Result<()> {
    // Reject FIFOs before opening them, then bind ownership to the actual input.
    if !fs::metadata(path(input))?.is_file() {
        return Err(bad("input is not a regular file"));
    }
    let mut source = fs::File::open(path(input))?;
    let meta = source.metadata()?;
    if !meta.is_file() {
        return Err(bad("input is not a regular file"));
    }
    if cmd == "strip" {
        match bu_ar::Archive::detect(source, path(input))? {
            bu_ar::Input::Archive(archive) => {
                return publish(
                    path(dest),
                    |file| {
                        archive.rewrite(file, |bytes| {
                            let elf = object(bytes, args)?;
                            rewrite::transform(&elf, args, true)
                        })
                    },
                    &meta,
                    args.has("preserve-dates"),
                    dest == input,
                )
            }
            bu_ar::Input::Object(file) => source = file,
        }
    }
    let mut data = Vec::new();
    source.read_to_end(&mut data)?;
    let result = if cmd == "elfedit" {
        header::update(&data, args)?
    } else if cmd == "objcopy" && args.get("input-target") == Some(b"binary") {
        rewrite::from_binary(&data, input, args)?
    } else {
        let elf = object(&data, args)?;
        let bytes = rewrite::transform(&elf, args, cmd == "strip")?;
        for item in args.values("dump-section") {
            let (section, out) = rewrite::pair(item)?;
            let sec = elf
                .section(section)
                .ok_or_else(|| bad("section not found"))?;
            if out == input || out == dest {
                return Err(bad("dump path is also an object operand"));
            }
            publish(path(out), |f| f.write_all(sec.data), &meta, false, false)?;
        }
        bytes
    };
    if args.has("verbose") {
        std::io::stdout()
            .lock()
            .write_all(&[b"copy from ".as_slice(), input, b" to ", dest, b"\n"].concat())?;
    }
    publish(
        path(dest),
        |f| f.write_all(&result),
        &meta,
        args.has("preserve-dates"),
        cmd == "strip" && dest == input,
    )
}

fn object<'a>(data: &'a [u8], args: &Args) -> Result<Elf<'a>> {
    let elf = Elf::parse(data).map_err(bad)?;
    let target = match elf.machine {
        183 => b"elf64-littleaarch64".as_slice(),
        62 => b"elf64-x86-64",
        _ => return Err(bad("unsupported ELF target")),
    };
    for key in ["input-target", "target", "output-target"] {
        if let Some(t) = args.get(key) {
            if t != target && t != b"elf64-little" && !(t == b"binary" && key == "output-target") {
                return Err(bad("unsupported object format"));
            }
        }
    }
    Ok(elf)
}

fn execute(cmd: &str, version: &str, argv: impl Iterator<Item = OsString>) -> Result<()> {
    let args = Args::parse(cmd, argv)?;
    if args.has("help") {
        let usage = match cmd {
            "strip" => {
                "[-sgp] [-R SECTION] [-o OUTPUT] FILE...\nRemove static symbols, debugging data, or selected sections."
            }
            "objcopy" => {
                "[-Sg] [-O binary] [-j SECTION] [-R SECTION] INPUT [OUTPUT]\nCopy an ELF image. Use --add-section or --dump-section with NAME=FILE."
            }
            _ => {
                "--output-FIELD VALUE FILE...\nSet type, mach, osabi, or abiversion. Restrict matches with --input-FIELD."
            }
        };
        return writeln!(std::io::stdout().lock(), "Usage: {cmd} {usage}");
    }
    if args.has("version") {
        return writeln!(std::io::stdout().lock(), "{cmd} (Wonderland) {version}");
    }
    if args.has("info") {
        return writeln!(
            std::io::stdout().lock(),
            "elf64-littleaarch64 elf64-x86-64 binary"
        );
    }
    let files = &args.files;
    if files.is_empty() {
        return Err(bad("missing input file"));
    }
    if (cmd == "objcopy" && files.len() > 2) || (args.has("output") && files.len() > 1) {
        return Err(bad("too many input files"));
    }
    let (inputs, dest) = if cmd == "objcopy" {
        (&files[..1], files.get(1).map(Vec::as_slice))
    } else {
        (&files[..], args.get("output"))
    };
    let mut failure = false;
    for input in inputs {
        if let Err(e) = process(cmd, &args, input, dest.unwrap_or(input)) {
            let mut out = std::io::stderr().lock();
            write!(out, "{cmd}: ")?;
            out.write_all(input)?;
            writeln!(out, ": {e}")?;
            failure = true;
        }
    }
    if failure {
        return Err(bad(""));
    }
    Ok(())
}

pub fn run(cmd: &str, version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    match execute(cmd, version, argv) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if !e.to_string().is_empty() {
                let _ = writeln!(std::io::stderr().lock(), "{cmd}: {e}");
            }
            ExitCode::FAILURE
        }
    }
}

#[test]
fn inplace_strip_preserves_identity_and_dates() {
    let dir = std::env::temp_dir().join(format!("elf-strip-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let target = dir.join("asset.o");
    let import = Args::parse(
        "objcopy",
        ["-Ibinary", "-Oelf64-x86-64"]
            .into_iter()
            .map(OsString::from),
    )
    .unwrap();
    fs::write(
        &target,
        rewrite::from_binary(b"data", b"asset", &import).unwrap(),
    )
    .unwrap();
    let file = fs::File::open(&target).unwrap();
    file.set_modified(std::time::UNIX_EPOCH).unwrap();
    file.set_permissions(fs::Permissions::from_mode(0o6755))
        .unwrap();
    let old = file.metadata().unwrap();
    let name = target.as_os_str().as_bytes();
    let options = Args::parse("strip", [OsString::from("-p")].into_iter()).unwrap();
    process("strip", &options, name, name).unwrap();
    let new = target.metadata().unwrap();
    fs::remove_file(&target).unwrap();
    fs::remove_dir(dir).unwrap();
    assert_eq!(
        (new.uid(), new.gid(), new.mode(), new.mtime()),
        (old.uid(), old.gid(), old.mode(), old.mtime())
    );
}
