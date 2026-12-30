//! mkfs.breenfs(8). The volume comes from the crate that makes Breenix's own images
//! (tools/breenfs), so there is one writer of new volumes. This is the part that a person meets:
//! what is on the device, whether it is in use, and whether to go on.
use breenfs::format::{Time, BLOCK_SIZE};
use breenfs::populate::ImageRuns;
use breenfs::volume::{Volume, BLOCKS};
use bu_diag::Diagnostics;
use bu_opt::{Arg, Parsed, Spec};
use bu_uuid::Uuid;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Error, ErrorKind, IsTerminal, Result, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

#[path = "../../../../tools/breenfs/src/image_device.rs"]
mod image_device;
use image_device::ImageDevice;

const NAME: &str = "mkfs.breenfs";
const HELP: &str = "Usage: mkfs.breenfs [OPTIONS] DEVICE
Make a BreenFS file system on a block device or in an image file.
  -L, --label LABEL  Give it a name of up to 64 bytes
  -U, --uuid UUID    Use this UUID, or random (the default)
  -f, --force        Do not ask before replacing what is there
  -n, --dry-run      Say what would be made, and write nothing
  -q, --quiet        Do not say what was made
  -h, --help         Show this guide
  -V, --version      Show the version
";
const OPTIONS: &[Spec] = &[
    Spec::new("label", Some('L'), Arg::Required),
    Spec::new("uuid", Some('U'), Arg::Required),
    Spec::new("force", Some('f'), Arg::Flag),
    Spec::new("force", Some('F'), Arg::Flag),
    Spec::new("dry-run", Some('n'), Arg::Flag),
    Spec::new("quiet", Some('q'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::quiet_sigpipe();
    let diag = Diagnostics(NAME);
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(parsed) => parsed,
        Err(e) => return diag.usage_os(&e, 1),
    };
    let has = |name| parsed.options.iter().any(|o| o.name == name);
    if has("help") {
        return diag.help(HELP, 0);
    }
    if has("version") {
        return diag.version(env!("CARGO_PKG_VERSION"), 0);
    }
    let [device] = parsed.operands[..] else {
        let reason = match parsed.operands.first() {
            None => "no device was given",
            Some(_) => "expected one device",
        };
        return diag.usage(reason, 1);
    };
    let mut out = bu_sys::stdout();
    let done = run(&parsed, device, &mut out);
    match out.flush().and(done) {
        Ok(()) => ExitCode::SUCCESS,
        // There is nothing left to say.
        Err(e) if e.kind() == ErrorKind::Interrupted => ExitCode::from(1),
        Err(e) => diag.plain_operand(device, bu_diag::file_error(&e)),
    }
}

fn run(parsed: &Parsed<'_>, device: &OsStr, out: &mut impl Write) -> Result<()> {
    let has = |name| parsed.options.iter().any(|o| o.name == name);
    let value = |name| parsed.options.iter().rfind(|o| o.name == name)?.value;
    let label = label(value("label").unwrap_or_default())?;
    let uuid = uuid(value("uuid"))?;
    let (path, dry) = (Path::new(device), has("dry-run"));
    if !dry && bu_probe::refuse_in_use(Some(NAME), path, "will not make a file system here!")? {
        return Err(ErrorKind::Interrupted.into());
    }
    // This keeps others from mounting the device until the end.
    let mut file = bu_probe::image(path, !dry)?;
    if !dry {
        file = bu_ext2::writable(file)?;
    }
    let blocks = bu_probe::size(&file)? / BLOCK_SIZE as u64;
    if !BLOCKS.contains(&blocks) {
        return Err(Error::other("a BreenFS needs at least 64 MiB, and has at most 1 EiB"));
    }
    let known = bu_ext2::contents(out, &mut file, 0, device)?;
    if known && !dry && !has("force") {
        proceed(out)?;
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let volume = Volume {
        blocks,
        uuid: uuid.0,
        hash_key: random()?,
        label,
        time: Time { seconds: now.as_secs() as i64, nanos: now.subsec_nanos() },
        writer: concat!("mkfs.breenfs ", env!("CARGO_PKG_VERSION")).as_bytes(),
        journal: true,
        used: true,
    };
    if !dry {
        write(&volume, file)?;
    }
    if !has("quiet") {
        let size = blocks * BLOCK_SIZE as u64 >> 20;
        let done = if dry { "Would make" } else { "Made" };
        out.write_all(&[done.as_bytes(), b" a BreenFS of ", size.to_string().as_bytes(), b" MiB on "].concat())?;
        out.write_all(&[device.as_bytes(), b"\nUUID:  ", uuid.to_string().as_bytes(), b"\n"].concat())?;
        let name = label.split(|&b| b == 0).next().unwrap_or_default();
        if !name.is_empty() {
            writeln!(out, "Label: {}", bu_ext2::spelled(name))?;
        }
    }
    Ok(())
}

/// Ask whether to go on. Without a person there, only -f does.
fn proceed(out: &mut impl Write) -> Result<()> {
    if !io::stdin().is_terminal() {
        out.flush()?;
        return Err(Error::other("holds something already; -f replaces it"));
    }
    write!(out, "Proceed anyway? (y,N) ")?;
    out.flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    match answer.trim() {
        "y" | "Y" | "yes" | "YES" => Ok(()),
        _ => Err(ErrorKind::Interrupted.into()),
    }
}

fn write(volume: &Volume<'_>, file: File) -> Result<()> {
    let failed = |e| match e {
        breenfs::ops::Error::ENOMEM => ErrorKind::OutOfMemory.into(),
        _ => Error::other("could not write the file system"),
    };
    let after = file.try_clone()?;
    let device = ImageDevice { file: Mutex::new(file), blocks: volume.blocks, written: Mutex::new(None) };
    volume.clear(&device).map_err(failed)?;
    let mut open = volume.begin(&device).map_err(failed)?;
    ImageRuns::new(&device).commit(open.files, &mut open.committer).map_err(failed)?;
    // What had partitions has none now. A partition or a file has no table to read again.
    let _ = bu_probe::reread(&after);
    Ok(())
}

fn label(name: &OsStr) -> Result<[u8; 64]> {
    let mut label = [0; 64];
    let bytes = name.as_bytes();
    let Some(place) = label.get_mut(..bytes.len()) else {
        return Err(Error::other(format!("the label has {} bytes, and 64 fit", bytes.len())));
    };
    place.copy_from_slice(bytes);
    Ok(label)
}

fn uuid(text: Option<&OsStr>) -> Result<Uuid> {
    match text.map(OsStr::as_bytes) {
        None | Some(b"random") => Ok(Uuid::v4(random()?)),
        Some(text) => {
            let shown = bu_ext2::spelled(text);
            Uuid::parse(text).ok_or_else(|| Error::other(format!("'{shown}' is no UUID")))
        }
    }
}

fn random() -> Result<[u8; 16]> {
    let mut bytes = [0; 16];
    match bu_sys::random_bytes(&mut bytes)? {
        16 => Ok(bytes),
        _ => Err(Error::other("short random read")),
    }
}
