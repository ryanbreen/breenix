//! Text keyboard wire types, numbers and limits from libbreenix::kd and
//! docs/console/contract.md §§4.1, 9.3. Keep raw pointers here.
pub use libbreenix::kd::*;
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Write},
    os::{
        fd::AsFd,
        unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    },
    process::ExitCode,
};

pub mod map;

pub struct Console(pub File);

impl Console {
    pub fn open(path: &OsStr) -> io::Result<Self> {
        File::options()
            .read(true)
            .custom_flags(libbreenix::pty::O_NOCTTY)
            .open(path)
            .map(Self)
    }
    pub fn stdin() -> io::Result<Self> {
        Ok(Self(io::stdin().as_fd().try_clone_to_owned()?.into()))
    }
    #[cfg(target_os = "breenix")]
    fn call(&self, request: u64, arg: u64) -> io::Result<i32> {
        use libbreenix::{
            error::Error,
            syscall::{nr, raw},
        };
        use std::os::fd::AsRawFd;
        // SAFETY: private callers pass the scalar or live wire buffer for request.
        let result = unsafe { raw::syscall3(nr::IOCTL, self.0.as_raw_fd() as u64, request, arg) };
        Error::from_syscall(result as i64)
            .map(|n| n as i32)
            .map_err(|Error::Os(e)| io::Error::from_raw_os_error(e as i32))
    }
    // Keep Breenix action codes off the host keyboard.
    #[cfg(not(target_os = "breenix"))]
    fn call(&self, _request: u64, _arg: u64) -> io::Result<i32> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn object<T>(&self, request: u64, mut value: T) -> io::Result<T> {
        self.call(request, std::ptr::addr_of_mut!(value) as u64)?;
        Ok(value)
    }
    pub fn mode(&self) -> io::Result<u8> {
        Ok(self.object(KDGKBMODE, 0i32)? as u8)
    }
    pub fn set_mode(&self, n: u8) -> io::Result<()> {
        self.call(KDSKBMODE, n.into()).map(drop)
    }
    pub fn entry(&self, table: u8, index: u8) -> io::Result<u16> {
        Ok(self
            .object(
                KDGKBENT,
                KbEntry {
                    table,
                    index,
                    value: 0,
                },
            )?
            .value)
    }
    pub fn bind(&self, table: u8, index: u8, value: u16) -> io::Result<()> {
        self.object(
            KDSKBENT,
            KbEntry {
                table,
                index,
                value,
            },
        )
        .map(drop)
    }
    pub fn string(&self, function: u8) -> io::Result<Vec<u8>> {
        let data = self.object(
            KDGKBSENT,
            KbString {
                function,
                string: [0; 512],
            },
        )?;
        Ok(data.string.into_iter().take_while(|b| *b != 0).collect())
    }
    pub fn set_string(&self, function: u8, text: &[u8]) -> io::Result<()> {
        let mut data = KbString {
            function,
            string: [0; 512],
        };
        if text.len() >= data.string.len() || text.contains(&0) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        data.string[..text.len()].copy_from_slice(text);
        self.object(KDSKBSENT, data).map(drop)
    }
    pub fn accents(&self) -> io::Result<Vec<[u8; 3]>> {
        let data = self.object(
            KDGKBDIACR,
            Accents {
                count: 0,
                triples: [[0; 3]; 256],
            },
        )?;
        Ok(data.triples[..data.count as usize].to_vec())
    }
    pub fn set_accents(&self, items: &[[u8; 3]]) -> io::Result<()> {
        let mut data = Accents {
            count: items.len() as u32,
            triples: [[0; 3]; 256],
        };
        if items.len() > data.triples.len() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        data.triples[..items.len()].copy_from_slice(items);
        self.object(KDSKBDIACR, data).map(drop)
    }
    pub fn code(&self, scan: u8) -> io::Result<u8> {
        Ok(self
            .object(
                KDGETKEYCODE,
                Keycode {
                    scancode: scan.into(),
                    keycode: 0,
                },
            )?
            .keycode as u8)
    }
    pub fn assign(&self, scan: u8, code: u8) -> io::Result<()> {
        self.object(
            KDSETKEYCODE,
            Keycode {
                scancode: scan.into(),
                keycode: code.into(),
            },
        )
        .map(drop)
    }
    // VT_GETSTATE, VT_ACTIVATE, VT_WAITACTIVE, TIOCLINUX (contract §4.1).
    pub fn state(&self) -> io::Result<[u16; 3]> {
        self.object(0x5603, [0; 3])
    }
    pub fn activate(&self, n: u16) -> io::Result<()> {
        self.call(0x5606, n.into())?;
        self.call(0x5607, n.into()).map(drop)
    }
    pub fn log_terminal(&self) -> io::Result<u8> {
        let bytes = [17u8, 0];
        Ok(self.call(0x541c, bytes.as_ptr() as u64)? as u8)
    }
    pub fn set_log(&self, n: u8) -> io::Result<()> {
        self.object(0x541c, [11, n]).map(drop)
    }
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
    pub fn device(&self) -> io::Result<Console> {
        if let Some(path) = &self.console {
            return Console::open(path);
        }
        if let Ok(fd) = Console::stdin() {
            if fd.mode().is_ok() {
                return Ok(fd);
            }
        }
        Console::open(OsStr::new("/dev/tty0"))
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
    help: &str,
    options: &[(&str, u8)],
    run: fn(Args) -> io::Result<()>,
) -> ExitCode {
    let execute = || {
        let mut args = Args::default();
        let mut words = std::env::args_os().skip(1);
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
                    b'h' => return writeln!(io::stdout(), "{help}"),
                    b'V' => {
                        return writeln!(
                            io::stdout(),
                            "{name} (Breenix) {}",
                            env!("CARGO_PKG_VERSION")
                        )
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
            let _ = writeln!(io::stderr(), "{name}: {e}");
            ExitCode::FAILURE
        }
    }
}
