//! Interactive partition editor, following cfdisk(8).
#![forbid(unsafe_code)]
mod editor;

use bu_opt::{Arg, Spec};
use bu_part::Table;
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Error, Result, Write},
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
    path::Path,
    process::ExitCode,
};

const OPTIONS: &[Spec] = &[
    Spec::new("read-only", Some('r'), Arg::Flag),
    Spec::new("zero", Some('z'), Arg::Flag),
    Spec::new("color", Some('L'), Arg::Optional),
    Spec::new("lock", None, Arg::Optional),
    Spec::new("sector-size", Some('b'), Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

const HELP: &str = "Usage: cfdisk [OPTIONS] [IMAGE]
Breenix Wonderland editor for MBR or GPT. Only regular files can be saved.
  -r, --read-only    prohibit saving the table
  -z, --zero         begin with a blank table in memory
  -b, --sector-size SIZE   use 512-byte sectors
  -L, --color[=WHEN]       highlight the selection (auto, always, or never)
      --lock[=MODE]        request an exclusive lock (yes, no, or nonblock)
  -h, --help         show these instructions
  -V, --version      show the compatible util-linux release
Use h for keys, W to request a write, and q to leave.";

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args = argv.skip(1).collect::<Vec<_>>();
    match run(&args) {
        Ok(code) => code,
        Err(e) => {
            let _ = writeln!(io::stderr(), "cfdisk: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[OsString]) -> Result<ExitCode> {
    let parsed = match bu_opt::getopt_native(OPTIONS, args) {
        Ok(p) => p,
        Err(msg) => {
            let mut err = io::stderr().lock();
            err.write_all(b"cfdisk: ")?;
            err.write_all(msg.as_bytes())?;
            writeln!(err, "\nTry 'cfdisk --help' for more information.")?;
            return Ok(ExitCode::FAILURE);
        }
    };
    let mut read_only = false;
    let mut blank = false;
    let mut color = std::env::var_os("NO_COLOR").is_none();
    let env_lock = std::env::var_os("LOCK_BLOCK_DEVICE");
    let mut lock = env_lock
        .as_deref()
        .map_or(b"no".as_slice(), OsStr::as_bytes);
    for option in parsed.options {
        let value = option.value.map(OsStr::as_bytes);
        match option.name {
            "help" => {
                writeln!(io::stdout(), "{HELP}")?;
                return Ok(ExitCode::SUCCESS);
            }
            "version" => {
                // Compatibility banner from the pinned cfdisk -V capture.
                writeln!(io::stdout(), "cfdisk from util-linux 2.41.5")?;
                return Ok(ExitCode::SUCCESS);
            }
            "zero" => blank = true,
            "read-only" => read_only = true,
            "lock" => lock = value.unwrap_or(b"yes"),
            "color" => {
                color = match value.unwrap_or(b"auto") {
                    b"auto" => std::env::var_os("NO_COLOR").is_none(),
                    b"always" => true,
                    b"never" => false,
                    _ => return Err(Error::other("invalid color mode")),
                }
            }
            "sector-size" if value != Some(b"512") => {
                return Err(Error::other("only 512-byte sectors are supported"))
            }
            _ => (),
        }
    }
    let path = match parsed.operands.as_slice() {
        [] => Path::new("/dev/sda"),
        [name] => Path::new(name),
        _ => return Err(Error::other("unexpected argument")),
    };
    let open = || -> Result<(File, bool)> {
        if read_only || !fs::metadata(path)?.is_file() {
            return Ok((File::open(path)?, true));
        }
        match bu_probe::image(path, true) {
            Ok(image) => Ok((image, false)),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Ok((File::open(path)?, true)),
            Err(e) => Err(e),
        }
    };
    let (mut file, read_only) = match open() {
        Ok(f) => f,
        Err(e) => {
            let mut err = io::stderr().lock();
            err.write_all(b"cfdisk: cannot open ")?;
            err.write_all(path.as_os_str().as_bytes())?;
            let message = e.to_string();
            writeln!(
                err,
                ": {}",
                message.split(" (os error ").next().unwrap_or_default()
            )?;
            return Ok(ExitCode::FAILURE);
        }
    };
    // Same exclusive and nonblocking operation bits as flock(1).
    match lock {
        b"0" | b"no" => (),
        b"1" | b"yes" => bu_sys::launch::lock_number(file.as_raw_fd(), 2)?,
        b"nonblock" => bu_sys::launch::lock_number(file.as_raw_fd(), 2 | 4)?,
        _ => return Err(Error::other("invalid lock mode")),
    }
    let table = if blank { None } else { Table::load(&mut file)? };
    let meta = file.metadata()?;
    let bytes = meta.len();
    #[cfg(any(target_os = "linux", target_os = "breenix"))]
    let bytes = {
        use std::os::{fd::AsFd, unix::fs::FileTypeExt};
        if meta.file_type().is_block_device() {
            bu_sys::disk::Block::Size.apply(file.as_fd())?
        } else {
            bytes
        }
    };
    editor::run(&mut file, table, (bytes / 512) as usize, read_only, color)?;
    Ok(ExitCode::SUCCESS)
}

fn dump(table: &Table, path: &OsStr) -> Result<()> {
    let mut script = Vec::new();
    writeln!(
        script,
        "label: {}\nlabel-id: {}\nunit: sectors\nsector-size: 512",
        table.label(),
        table.id
    )?;
    if table.gpt {
        writeln!(
            script,
            "first-lba: {}\nlast-lba: {}",
            table.first, table.last
        )?;
    }
    for (index, part) in table.parts() {
        write!(
            script,
            "{index} : start={}, size={}, type={}",
            part.start, part.size, part.kind
        )?;
        if part.boot {
            write!(script, ", bootable")?;
        }
        if table.gpt {
            write!(script, ", uuid={}", part.uuid)?;
            if !part.name.is_empty() {
                write!(script, ", name=\"")?;
                for b in part.name.bytes() {
                    if b.is_ascii_control() || matches!(b, b'\\' | b'"') {
                        write!(script, "\\x{b:02x}")?;
                    } else {
                        script.push(b);
                    }
                }
                script.push(b'"');
            }
            if part.attributes != 0 {
                if part.attributes & 0x0000_ffff_ffff_fff8 != 0 {
                    return Err(Error::other("cannot export reserved GPT attributes"));
                }
                let mut attrs = Vec::new();
                for (bit, name) in [
                    "RequiredPartition",
                    "NoBlockIOProtocol",
                    "LegacyBIOSBootable",
                ]
                .iter()
                .enumerate()
                {
                    if part.attributes & (1 << bit) != 0 {
                        attrs.push(name.to_string());
                    }
                }
                let bits = (48..64)
                    .filter(|i| part.attributes & (1 << i) != 0)
                    .map(|i| i.to_string())
                    .collect::<Vec<_>>();
                if !bits.is_empty() {
                    attrs.push(format!("GUID:{}", bits.join(",")));
                }
                write!(script, ", attrs=\"{}\"", attrs.join(" "))?;
            }
        }
        writeln!(script)?;
    }
    File::create_new(path)?.write_all(&script)
}
