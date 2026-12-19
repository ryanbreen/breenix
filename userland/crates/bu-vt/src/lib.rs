//! Text console ABI, docs/console/contract.md §§1.1–1.3 and 4.1.
//! Request numbers from ioctl_list(2), VT layouts from ioctl_vt(2).
use bu_diag::file_error;
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io,
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::Path,
};

pub const LAST: u8 = 8; // Contract §1.1.
pub const DEVICE: Spec = Spec::new("console", Some('C'), Arg::Required);

pub fn options<'a>(
    name: &str,
    version: &str,
    args: &'a [OsString],
    specs: impl IntoIterator<Item = Spec>,
    help: &str,
) -> Parsed<'a> {
    let mut table = vec![
        Spec::new("help", Some('h'), Arg::Flag),
        Spec::new("version", Some('V'), Arg::Flag),
    ];
    table.extend(specs);
    let p = bu_opt::parse_native(&table, args, name == "openvt", |_| false)
        .unwrap_or_else(|e| bu_run::fail(name, e, 1));
    for o in &p.options {
        let diag = bu_diag::Diagnostics(name);
        let status = match o.name {
            "help" => diag.report_help(&format!("Usage: {name} {help}\n  -h, --help     Show usage\n  -V, --version  Show version\n"), 0),
            "version" => diag.report_version(version, 0),
            _ => continue,
        };
        std::process::exit(i32::from(status != std::process::ExitCode::SUCCESS))
    }
    p
}

pub fn number(name: &str, word: &OsStr, zero: bool) -> u8 {
    if word.as_bytes().iter().all(u8::is_ascii_digit) {
        if let Some(n) = word
            .to_str()
            .and_then(|s| s.parse::<u8>().ok())
            .filter(|&n| (zero || n > 0) && n <= LAST)
        {
            return n;
        }
    }
    let mut msg = OsString::from("invalid terminal number: ");
    msg.push(word);
    bu_run::fail(name, msg, 1)
}

pub fn checked<T>(name: &str, path: impl AsRef<OsStr>, result: io::Result<T>) -> T {
    result.unwrap_or_else(|e| {
        let mut msg = path.as_ref().to_owned();
        msg.push(": ");
        msg.push(file_error(&e));
        bu_run::fail(name, msg, 1)
    })
}

pub fn open(path: impl AsRef<Path>, read: bool) -> io::Result<File> {
    // open(2): only the new session may claim a controlling terminal.
    File::options()
        .read(read)
        .write(true)
        .custom_flags(libbreenix::pty::O_NOCTTY)
        .open(path)
}

pub fn control(name: &str, device: Option<&OsStr>) -> File {
    let path = device.unwrap_or(OsStr::new("/dev/tty0"));
    match open(path, false) {
        Err(e) if device.is_none() && e.kind() == io::ErrorKind::PermissionDenied => {
            checked(name, "/dev/tty", open("/dev/tty", false))
        }
        result => checked(name, path, result),
    }
}

#[cfg(any(target_os = "breenix", target_os = "linux"))]
fn request(fd: &File, op: u64, arg: u64) -> io::Result<u64> {
    use libbreenix::{
        error::Error,
        syscall::{nr, raw},
    };
    use std::os::fd::AsRawFd;
    // SAFETY: only the typed wrappers below supply arguments. Buffers
    // have the contract's exact size and remain live until ioctl returns.
    let rc = unsafe { raw::syscall3(nr::IOCTL, fd.as_raw_fd() as u64, op, arg) };
    Error::from_syscall(rc as i64).map_err(|Error::Os(e)| io::Error::from_raw_os_error(e as i32))
}

#[cfg(not(any(target_os = "breenix", target_os = "linux")))]
fn request(_: &File, _: u64, _: u64) -> io::Result<u64> {
    Err(io::ErrorKind::Unsupported.into())
}

pub fn state(fd: &File) -> io::Result<(u8, u16)> {
    let mut state = [0u16; 3];
    request(fd, 0x5603, state.as_mut_ptr() as u64)?; // VT_GETSTATE
    Ok((state[0] as u8, state[2]))
}

pub fn free(fd: &File) -> io::Result<Option<u8>> {
    let mut n = -1i32;
    request(fd, 0x5600, (&raw mut n) as u64)?; // VT_OPENQRY
    Ok(u8::try_from(n).ok().filter(|n| (1..=LAST).contains(n)))
}

pub fn switch(fd: &File, n: u8) -> io::Result<()> {
    request(fd, 0x5606, n.into())?; // VT_ACTIVATE
    request(fd, 0x5607, n.into())?; // VT_WAITACTIVE
    Ok(())
}

/// Turn console switching off, or on again. Only root may (contract 4.4).
pub fn lock_switch(fd: &File, lock: bool) -> io::Result<()> {
    request(fd, if lock { 0x560b } else { 0x560c }, 0).map(drop) // VT_LOCKSWITCH
}

pub fn release(fd: &File, n: u8) -> io::Result<()> {
    request(fd, 0x5608, n.into()).map(drop) // VT_DISALLOCATE
}

pub fn redirect(fd: &File) -> io::Result<()> {
    request(fd, 0x541d, 0).map(drop) // TIOCCONS(2const), D5
}

// TIOCLINUX, Breenix subcodes from contract §4.1.
pub fn set_log(fd: &File, n: u8) -> io::Result<()> {
    let bytes = [11, n];
    request(fd, 0x541c, bytes.as_ptr() as u64).map(drop)
}

pub fn log(fd: &File) -> io::Result<u8> {
    let code = 17u8;
    request(fd, 0x541c, (&raw const code) as u64).map(|n| n as u8)
}

// Contract §9.3. Snapshot just the unmodified positions a fixture uses.
use libbreenix::kd;
pub fn keyboard_mode(fd: &File) -> io::Result<i32> {
    let mut mode = 0i32;
    request(fd, kd::KDGKBMODE, (&raw mut mode) as u64)?;
    Ok(mode)
}
pub fn restore_mode(fd: &File, mode: i32) -> io::Result<()> {
    request(fd, kd::KDSKBMODE, mode as u64).map(drop)
}
pub fn key(fd: &File, index: u8) -> io::Result<kd::KbEntry> {
    let mut entry = kd::KbEntry {
        index,
        ..Default::default()
    };
    request(fd, kd::KDGKBENT, (&raw mut entry) as u64)?;
    Ok(entry)
}
pub fn restore_key(fd: &File, entry: &kd::KbEntry) -> io::Result<()> {
    request(fd, kd::KDSKBENT, entry as *const _ as u64).map(drop)
}

pub mod font;
