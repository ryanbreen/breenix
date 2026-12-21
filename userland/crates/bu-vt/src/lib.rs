//! Text console commands' shared parts, docs/console/contract.md
//! sections 1.1 to 1.3 and 4.1. The requests are bu_sys::console's.
#![forbid(unsafe_code)]
use bu_diag::file_error;
use bu_opt::{Arg, Parsed, Spec};
use bu_sys::console;
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
};

pub use console::{log, redirect, set_log};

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
    let access = if read {
        console::Access::ReadWrite
    } else {
        console::Access::Write
    };
    console::open(path.as_ref(), access, false)
}

/// Why no console could be reached. The words are the reference's, which
/// prints them without the command's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Missing {
    /// The named device did not open, or is not a console.
    Device(OsString),
    /// The default devices are not consoles.
    Any,
}

impl Missing {
    pub fn message(&self) -> Vec<u8> {
        match self {
            Self::Device(path) => [b"Couldn't open ", path.as_bytes()].concat(),
            Self::Any => b"Couldn't get a file descriptor referring to the console.".to_vec(),
        }
    }

    pub fn exit(&self) -> ! {
        let mut line = self.message();
        line.push(b'\n');
        let _ = io::stderr().lock().write_all(&line);
        std::process::exit(1)
    }
}

/// Open `path` if it is a console: one that answers VT_GETSTATE. The open
/// does not block, so a named FIFO or other device that would wait for a
/// peer is refused at once; the descriptor carries only requests.
pub fn console_at(path: &Path, read: bool) -> Option<File> {
    let access = if read {
        console::Access::ReadWrite
    } else {
        console::Access::Write
    };
    console::open(path, access, true)
        .ok()
        .filter(|fd| console::state(fd).is_ok())
}

/// The console that requests go to: `device`, or else the first of
/// /dev/tty0 and /dev/tty that is a console. tty0 is group-writable; a user
/// logged in on a VT may instead have permission only on their own.
pub fn find(device: Option<&OsStr>, read: bool) -> Result<File, Missing> {
    locate(device, read).map(|(_, fd)| fd)
}

/// find(), with the path of the console it opened.
pub fn locate(device: Option<&OsStr>, read: bool) -> Result<(&OsStr, File), Missing> {
    if let Some(path) = device {
        return console_at(Path::new(path), read)
            .map(|fd| (path, fd))
            .ok_or_else(|| Missing::Device(path.to_owned()));
    }
    ["/dev/tty0", "/dev/tty"]
        .into_iter()
        .find_map(|path| console_at(Path::new(path), read).map(|fd| (OsStr::new(path), fd)))
        .ok_or(Missing::Any)
}

pub fn control(device: Option<&OsStr>) -> File {
    find(device, false).unwrap_or_else(|missing| missing.exit())
}

/// The shown console and the mask of consoles in use (VT_GETSTATE).
pub fn state(fd: &File) -> io::Result<(u8, u16)> {
    let state = console::state(fd)?;
    Ok((state.active as u8, state.mask))
}

/// The first free console within the contract's range (VT_OPENQRY).
pub fn free(fd: &File) -> io::Result<Option<u8>> {
    let n = console::free(fd)?;
    Ok(u8::try_from(n).ok().filter(|n| (1..=LAST).contains(n)))
}

/// Show console `n` and wait until it is shown.
pub fn switch(fd: &File, n: u8) -> io::Result<()> {
    console::activate(fd, n.into())?;
    console::wait_active(fd, n.into())
}

/// Turn console switching off, or on again. Only root may (contract 4.4).
pub fn lock_switch(fd: &File, lock: bool) -> io::Result<()> {
    console::lock_switch(fd, lock)
}

/// Free console `n`, or, for 0, each unused one (VT_DISALLOCATE).
pub fn release(fd: &File, n: u8) -> io::Result<()> {
    console::release(fd, n.into())
}

// Contract §9.3. Snapshot just the unmodified positions a fixture uses.
pub fn keyboard_mode(fd: &File) -> io::Result<u8> {
    console::keyboard_mode(fd)
}
pub fn restore_mode(fd: &File, mode: u8) -> io::Result<()> {
    console::set_keyboard_mode(fd, mode)
}

/// One position of the plain keymap table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub index: u8,
    pub value: u16,
}
pub fn key(fd: &File, index: u8) -> io::Result<Key> {
    Ok(Key {
        index,
        value: console::key(fd, 0, index)?,
    })
}
pub fn restore_key(fd: &File, key: &Key) -> io::Result<()> {
    console::set_key(fd, 0, key.index, key.value)
}

pub mod font;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_that_is_not_a_console_is_named() {
        let missing = find(Some(OsStr::from_bytes(b"/dev/null")), false).unwrap_err();
        assert_eq!(missing.message(), b"Couldn't open /dev/null");
        let name = OsStr::from_bytes(b"/nonexistent/\xff");
        assert_eq!(
            find(Some(name), false).unwrap_err().message(),
            b"Couldn't open /nonexistent/\xff"
        );
    }

    #[test]
    fn a_fifo_without_a_reader_is_refused_at_once() {
        // A blocking open would wait until some process opens the FIFO to read.
        let dir = std::env::temp_dir().join(format!("bu-vt-fifo-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let fifo = dir.join("device");
        bu_sys::make_node(&fifo, bu_sys::S_IFIFO | 0o600, 0).unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        let path = fifo.clone().into_os_string();
        std::thread::spawn(move || {
            let _ = send.send(find(Some(&path), false).map(drop));
        });
        let result = receive.recv_timeout(std::time::Duration::from_secs(10));
        std::fs::remove_file(&fifo).unwrap();
        std::fs::remove_dir(&dir).unwrap();
        assert_eq!(result.unwrap(), Err(Missing::Device(fifo.into_os_string())));
    }
}
