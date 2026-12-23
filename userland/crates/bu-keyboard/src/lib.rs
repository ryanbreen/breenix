//! Text keyboard commands' shared parts. Modes and wire fields from
//! ioctl_kd(2); Breenix's action values from docs/console/contract.md
//! §§4.1, 9.3. The requests are bu_sys::console's.
#![forbid(unsafe_code)]
use bu_sys::console;
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Write},
    os::{fd::AsFd, unix::ffi::OsStrExt},
    path::Path,
    process::ExitCode,
};

pub mod front;
pub mod map;
pub mod unicode;

pub const K_RAW: u8 = 0;
pub const K_XLATE: u8 = 1;
pub const K_MEDIUMRAW: u8 = 2;
pub const K_UNICODE: u8 = 3;
pub const K_OFF: u8 = 4;

// Breenix action values, contract §9.3. Names and modifier order from keymaps(5).
pub const HOLE: u16 = 0xd800;
pub const SHIFT: u16 = 0xd801;
// Consecutive actions in order of increasing modifier weight.
pub const ALTGR: u16 = SHIFT + 1;
pub const CONTROL: u16 = ALTGR + 1;
pub const ALT: u16 = CONTROL + 1;
pub const SHIFTL: u16 = ALT + 1;
pub const SHIFTR: u16 = SHIFTL + 1;
pub const CTRLL: u16 = SHIFTR + 1;
pub const CTRLR: u16 = CTRLL + 1;
pub const CAPS_LOCK: u16 = 0xd810;
pub const NUM_LOCK: u16 = 0xd811;
pub const SCROLL_LOCK: u16 = 0xd812;
pub const DECR_CONSOLE: u16 = 0xd820;
pub const INCR_CONSOLE: u16 = 0xd821;
pub const SCROLL_BACKWARD: u16 = 0xd822;
pub const SCROLL_FORWARD: u16 = 0xd823;
pub const CONSOLE_1: u16 = 0xd830;
pub const F1: u16 = 0xd900;
pub const DEAD: u16 = 0xda00;
pub const LETTER: u16 = 0xdb00;
pub const META: u16 = 0xdc00;
pub const SPECIAL: u16 = 0xdd00;
pub const META_F1: u16 = 0xde00;

pub struct Console(pub File);

impl Console {
    pub fn open(path: &OsStr) -> io::Result<Self> {
        console::open(Path::new(path), console::Access::Read, false).map(Self)
    }
    pub fn stdin() -> io::Result<Self> {
        Ok(Self(io::stdin().as_fd().try_clone_to_owned()?.into()))
    }
    pub fn mode(&self) -> io::Result<u8> {
        console::keyboard_mode(&self.0)
    }
    pub fn set_mode(&self, n: u8) -> io::Result<()> {
        console::set_keyboard_mode(&self.0, n)
    }
    pub fn entry(&self, table: u8, index: u8) -> io::Result<u16> {
        console::key(&self.0, table, index)
    }
    pub fn bind(&self, table: u8, index: u8, value: u16) -> io::Result<()> {
        console::set_key(&self.0, table, index, value)
    }
    pub fn string(&self, function: u8) -> io::Result<Vec<u8>> {
        console::key_string(&self.0, function)
    }
    pub fn set_string(&self, function: u8, text: &[u8]) -> io::Result<()> {
        console::set_key_string(&self.0, function, text)
    }
    pub fn accents(&self) -> io::Result<Vec<[u8; 3]>> {
        console::accents(&self.0)
    }
    pub fn set_accents(&self, items: &[[u8; 3]]) -> io::Result<()> {
        console::set_accents(&self.0, items)
    }
    pub fn code(&self, scan: u8) -> io::Result<u8> {
        Ok(console::keycode(&self.0, scan.into())? as u8)
    }
    pub fn assign(&self, scan: u8, code: u8) -> io::Result<()> {
        console::set_keycode(&self.0, scan.into(), code.into())
    }
    // VT_GETSTATE, TIOCLINUX (contract §4.1).
    pub fn state(&self) -> io::Result<[u16; 3]> {
        let state = console::state(&self.0)?;
        Ok([state.active, state.signal, state.mask])
    }
    pub fn log_terminal(&self) -> io::Result<u8> {
        console::log(&self.0)
    }
    pub fn set_log(&self, n: u8) -> io::Result<()> {
        console::set_log(&self.0, n)
    }
}

/// No console could be reached. The words are the reference's, which
/// prints them without the command's name.
#[derive(Debug)]
pub struct Unreachable(pub Option<OsString>);

impl Unreachable {
    pub fn message(&self) -> Vec<u8> {
        match &self.0 {
            Some(path) => [b"Couldn't open ", path.as_bytes()].concat(),
            None => b"Couldn't get a file descriptor referring to the console.".to_vec(),
        }
    }
}

impl std::fmt::Display for Unreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&String::from_utf8_lossy(&self.message()))
    }
}

impl std::error::Error for Unreachable {}

fn unreachable(path: Option<&OsStr>) -> io::Error {
    io::Error::other(Unreachable(path.map(OsStr::to_owned)))
}

/// Open `path` if it is a keyboard: a console that reports its mode.
pub fn keyboard_at(path: &OsStr) -> io::Result<Console> {
    Console::open(path)
        .ok()
        .filter(|dev| dev.mode().is_ok())
        .ok_or_else(|| unreachable(Some(path)))
}

/// Standard input, if it is a keyboard.
pub fn keyboard_stdin() -> io::Result<Console> {
    Console::stdin()
        .ok()
        .filter(|dev| dev.mode().is_ok())
        .ok_or_else(|| unreachable(None))
}
/// The keyboard a command acts on: the -C device alone when one is named,
/// or else the first of standard input, the controlling terminal, and the
/// foreground console that is a keyboard. A user logged in on a console
/// can reach their own terminal through /dev/tty without access to tty0.
pub fn keyboard(console: Option<&OsStr>) -> io::Result<Console> {
    search(
        console,
        || keyboard_stdin().ok(),
        |path| keyboard_at(path).ok(),
    )
    .map_err(io::Error::other)
}

fn search<T>(
    console: Option<&OsStr>,
    stdin: impl FnOnce() -> Option<T>,
    open: impl Fn(&OsStr) -> Option<T>,
) -> Result<T, Unreachable> {
    if let Some(path) = console {
        return open(path).ok_or_else(|| Unreachable(Some(path.to_owned())));
    }
    stdin()
        .or_else(|| open(OsStr::new("/dev/tty")))
        .or_else(|| open(OsStr::new("/dev/tty0")))
        .ok_or(Unreachable(None))
}

pub fn error(msg: &str) -> io::Error {
    io::Error::other(msg.to_owned())
}

#[derive(Default)]
pub struct Args {
    pub console: Option<OsString>,
    pub flags: Vec<u8>,
    pub operands: Vec<OsString>,
}
impl Args {
    /// The -C device, or else the first keyboard among standard input,
    /// /dev/tty, and /dev/tty0 (see [`keyboard`]).
    pub fn device(&self) -> io::Result<Console> {
        keyboard(self.console.as_deref())
    }
    pub fn has(&self, b: u8) -> bool {
        self.flags.contains(&b)
    }
    pub fn single(&self, choices: &[u8]) -> io::Result<Option<u8>> {
        let mut selected = choices.iter().copied().filter(|b| self.has(*b));
        let first = selected.next();
        if selected.next().is_some() {
            return Err(error("conflicting options"));
        }
        Ok(first)
    }
}

pub fn command(
    name: &str,
    version: &str,
    argv: impl Iterator<Item = OsString>,
    help: &str,
    options: &[(&str, u8)],
    run: fn(Args) -> io::Result<()>,
) -> ExitCode {
    let execute = || {
        let mut args = Args::default();
        let mut words = argv.skip(1);
        while let Some(word) = words.next() {
            let bytes = word.as_bytes();
            if bytes == b"--" {
                args.operands.extend(words);
                break;
            }
            if bytes == b"-" || !bytes.starts_with(b"-") {
                args.operands.push(word);
                continue;
            }
            let short;
            let flags = if let Some(long) = bytes.strip_prefix(b"--") {
                if name == "loadkeys" && long.starts_with(b"xkb-") {
                    return Err(error("XKB conversion requires libxkbcommon"));
                }
                let (opt, attached) = long
                    .iter()
                    .position(|b| *b == b'=')
                    .map_or((long, None), |i| (&long[..i], Some(&long[i + 1..])));
                let flag = match opt {
                    b"help" => b'h',
                    b"version" => b'V',
                    b"console" if name != "showkey" => b'C',
                    _ => {
                        options
                            .iter()
                            .find(|(s, _)| s.as_bytes() == opt)
                            .ok_or_else(|| error("unknown option"))?
                            .1
                    }
                };
                if let Some(value) = attached {
                    if flag != b'C' {
                        return Err(error("unexpected option value"));
                    }
                    args.console = Some(OsStr::from_bytes(value).to_owned());
                    continue;
                }
                short = [flag];
                &short[..]
            } else {
                &bytes[1..]
            };
            for (i, &flag) in flags.iter().enumerate() {
                match flag {
                    b'h' => return bu_diag::stdout(|out| writeln!(out, "{help}")),
                    b'V' => {
                        return bu_diag::stdout(|out| {
                            writeln!(out, "{}", bu_diag::version_line(name, version))
                        })
                    }
                    b'C' if name != "showkey" => {
                        let path = if i + 1 < flags.len() {
                            OsStr::from_bytes(&flags[i + 1..]).to_owned()
                        } else {
                            words
                                .next()
                                .ok_or_else(|| error("missing console device"))?
                        };
                        args.console = Some(path);
                        break;
                    }
                    b'b' if name == "loadkeys" => {
                        return Err(error("BusyBox binary keymaps are unsupported"))
                    }
                    _ if options.iter().any(|(_, b)| *b == flag) => args.flags.push(flag),
                    _ => return Err(error("unknown option")),
                }
            }
        }
        if !matches!(name, "loadkeys" | "setkeycodes") && !args.operands.is_empty() {
            return Err(error("unexpected argument"));
        }
        run(args)
    };
    match execute() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let mut err = io::stderr().lock();
            let _ = match e.get_ref().and_then(|e| e.downcast_ref::<Unreachable>()) {
                Some(missing) => err.write_all(&[missing.message(), b"\n".to_vec()].concat()),
                None => writeln!(err, "{name}: {e}"),
            };
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn keyboard_search_order() {
        // Without -C: standard input, then the controlling terminal, then
        // the foreground console; the first keyboard wins.
        let tried = RefCell::new(Vec::new());
        let open = |path: &OsStr| {
            tried.borrow_mut().push(path.to_owned());
            (path == "/dev/tty").then_some(path.to_owned())
        };
        assert_eq!(search(None, || None, open).unwrap(), "/dev/tty");
        assert_eq!(*tried.borrow(), ["/dev/tty"]);
        tried.borrow_mut().clear();
        let none = search(None, || None, |p: &OsStr| open(p).filter(|_| false));
        assert_eq!(none.unwrap_err().message(), Unreachable(None).message());
        assert_eq!(*tried.borrow(), ["/dev/tty", "/dev/tty0"]);
        // A named device is the only one tried, and its bytes are kept.
        tried.borrow_mut().clear();
        let named = OsStr::from_bytes(b"/dev/\xff");
        let err = search(Some(named), || Some(OsString::new()), open).unwrap_err();
        assert_eq!(err.message(), b"Couldn't open /dev/\xff");
        assert_eq!(*tried.borrow(), [named]);
    }
}
