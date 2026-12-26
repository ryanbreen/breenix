//! Parent-owned console state. execute() reaps the case group before
//! restore(), including on timeout. No font request exists in K12.
use bu_case::Case;
use bu_keyboard::{map::Map, *};
use libbreenix::input::{key, kind, Batch, Capability, Injector};
use std::{
    io::{self, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::OpenOptionsExt,
    },
    path::Path,
    process::Command,
};

fn check(ok: bool, message: &str) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(error(message))
    }
}
/// Give scancode `scan` the keycode `code`. An e0 scancode has 128 added to its second byte.
fn assign(dev: &Console, scan: u8, code: u8) -> io::Result<()> {
    bu_sys::console::set_keycode(&dev.0, scan.into(), code.into())
}
fn os(e: libbreenix::error::Error) -> io::Error {
    io::Error::other(e.to_string())
}

// Contract §§3, 4.1 and 9.3. Use tty7 only if it is free,
// in the background and separate from the log terminal.
const SPARE: u16 = 7;
// PC set 1, E0 48 (Up), E0 6F and 59 as indexed by contract §9.3.
const UP: u8 = 0xc8;
const SCANS: [u8; 3] = [UP, 0xef, 0x59];

pub struct Fixture {
    dev: Console,
    foreground: u16,
    log: u8,
    mode: u8,
    attrs: bu_sys::Termios,
    saved: Map,
    codes: [u8; 3],
    program: String,
    id: String,
    sent: bool,
    stopped: bool,
    armed: bool,
}

impl Fixture {
    pub fn prepare(case: &Case, binary: &Path, cmd: &mut Command) -> io::Result<Option<Self>> {
        let Some(test) = case.env.get("BTEST_KEYBOARD") else {
            return Ok(None);
        };
        check(
            case.env.get("BTEST_ROOT").is_some_and(|s| s == "1")
                && case.script.is_none()
                && !case.env.contains_key("BTEST_VT")
                && !case.env.contains_key("BTEST_TERMINAL"),
            "requires privileged console case",
        )?;
        let program = binary.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let control = Console::open("/dev/tty0".as_ref())?;
        let [foreground, _, open] = control.state()?;
        let log = control.log_terminal()?;
        check(
            open & (1 << SPARE) == 0 && foreground != SPARE && log != SPARE as u8,
            "tty7 busy",
        )?;
        let dev = Console(
            std::fs::File::options()
                .read(true)
                .write(true)
                .custom_flags(libbreenix::pty::O_NOCTTY)
                .open("/dev/tty7")?,
        );
        let mode = dev.mode()?;
        let attrs = bu_sys::terminal_attributes(dev.0.as_fd())?;
        let codes = [dev.code(UP)?, dev.code(0xef)?, dev.code(0x59)?];
        let mut saved = Map::default();
        if program == "loadkeys" {
            // The supplied layouts use the four low modifier bits.
            for t in 0..16 {
                for k in 0..=255 {
                    saved.keys.insert((t, k), dev.entry(t, k)?);
                }
            }
            for i in 0..=255 {
                saved.strings.insert(i, dev.string(i)?);
            }
        }
        if matches!(program, "loadkeys" | "dumpkeys") {
            saved.accents = Some(dev.accents()?);
        }
        let mut f = Self {
            dev,
            foreground,
            log,
            mode,
            attrs,
            saved,
            codes,
            program: program.into(),
            id: test
                .to_str()
                .ok_or_else(|| error("bad keyboard case"))?
                .into(),
            sent: false,
            stopped: false,
            armed: true,
        };
        if let Err(e) = f.setup(cmd) {
            f.restore()?;
            return Err(e);
        }
        Ok(Some(f))
    }

    fn setup(&mut self, cmd: &mut Command) -> io::Result<()> {
        let dev = &self.dev;
        let id = self.id.as_str();
        match self.program.as_str() {
            "loadkeys" => {
                cmd.arg("-C").arg("/dev/tty7");
                if let Some((table, key, _)) = self.binding() {
                    dev.bind(table, key, HOLE)?;
                }
            }
            "dumpkeys" => {
                cmd.arg("-C").arg("/dev/tty7");
                dev.set_accents(&[[b'^', b'a', 0xe2]])?;
            }
            "setkeycodes" => {
                cmd.arg("-C").arg("/dev/tty7");
                assign(dev, 0xef, 0)?;
                assign(dev, 0x59, 0)?;
            }
            "kbd_mode" => {
                cmd.stdin(dev.0.try_clone()?);
                dev.set_mode(if matches!(id, "ascii" | "query") {
                    K_UNICODE
                } else {
                    K_XLATE
                })?;
            }
            "showkey" => {
                cmd.stdin(dev.0.try_clone()?);
                bu_vt::switch(&dev.0, SPARE as u8)?;
                dev.set_mode(K_XLATE)?;
                if id == "keys" {
                    assign(dev, UP, 200)?
                }
            }
            _ => return Err(error("unknown keyboard fixture")),
        }
        Ok(())
    }

    // PC chart positions and keymaps(5) letter bindings. Poison the slot
    // first so even US on a fresh boot must write an assignment.
    fn binding(&self) -> Option<(u8, u8, u16)> {
        Some(match self.id.as_str() {
            "us" | "default" => (0, 16, LETTER + u16::from(b'q')),
            "uk" => (1, 4, 0xa3),
            "fr" => (0, 16, LETTER + u16::from(b'a')),
            "de" => (0, 21, LETTER + u16::from(b'z')),
            "dvorak" => (0, 31, LETTER + u16::from(b'o')),
            "overlay" => (1, 30, F1 + 30),
            _ => return None,
        })
    }

    pub fn observe(&mut self, err: &[u8], out: &[u8], pid: u32) -> io::Result<()> {
        if self.program != "showkey" {
            return Ok(());
        }
        // -a prints the reference's banner on stdout; -k and -s print
        // their prompt on stderr.
        let ready = if self.id == "ascii" {
            out.ends_with(b"Ctrl-D will terminate this program\n\n")
        } else {
            err.ends_with(b"Reading keyboard input\n")
        };
        if !self.sent && ready {
            check(self.dev.state()?[0] == SPARE, "lost foreground")?;
            // PC set 1 position 32 is D. key::A, key::UP and LEFT_CTRL
            // come from the input ABI. Use one press/release batch.
            let keys: &[u16] = match self.id.as_str() {
                "keys" => &[key::UP],
                "scan" => &[key::A],
                "ascii" => &[key::A, key::LEFT_CTRL, 32],
                _ => return Err(error("unknown input case")),
            };
            inject(keys)?;
            self.sent = true;
        }
        if self.id == "keys" && !self.stopped && out.ends_with(b"release\n") {
            bu_sys::process::kill(pid as i32, bu_sys::signal::SIGTERM)?;
            self.stopped = true;
        }
        Ok(())
    }

    pub fn check(&mut self) -> io::Result<()> {
        let dev = &self.dev;
        match self.program.as_str() {
            "loadkeys" => {
                if let Some((t, k, v)) = self.binding() {
                    check(dev.entry(t, k)? == v, "layout binding")?;
                }
                match self.id.as_str() {
                    "fr" => {
                        // Echo the physical Q position through the loaded AZERTY
                        // map. Wait for the input event before reading the cell.
                        bu_vt::switch(&dev.0, SPARE as u8)?;
                        dev.set_mode(K_XLATE)?;
                        let mut attrs = self.attrs;
                        bu_sys::terminal::cfmakeraw(&mut attrs);
                        attrs.c_lflag |= bu_sys::terminal::lflag::ECHO;
                        bu_sys::set_terminal_attributes(
                            dev.0.as_fd(),
                            bu_sys::terminal::TCSANOW,
                            &attrs,
                        )?;
                        (&dev.0).write_all(b"\x1b[H ")?;
                        (&dev.0).write_all(b"\x1b[H")?;
                        inject(&[key::Q])?;
                        use libbreenix::{
                            io::{poll, poll_events::POLLIN, PollFd},
                            termios, Fd,
                        };
                        let fd = Fd::from_raw(dev.0.as_raw_fd() as u64);
                        check(
                            poll(&mut [PollFd::new(fd, POLLIN)], 1000).map_err(os)? == 1,
                            "missing AZERTY input",
                        )?;
                        termios::tcflush(fd, termios::TCIFLUSH).map_err(os)?;
                        check(
                            std::fs::read("/dev/vcs7")?.first() == Some(&b'a'),
                            "AZERTY echo",
                        )?;
                    }
                    "bad-map" => check(
                        dev.entry(0, 30)? == self.saved.keys[&(0, 30)],
                        "partial load",
                    )?,
                    "overlay" => check(
                        dev.entry(4, 30)? == 26
                            && dev.string(30)? == b"\x1b[Z\xff"
                            && dev.accents()? == [[94, 97, 226]],
                        "overlay",
                    )?,
                    _ => (),
                }
            }
            "setkeycodes" => {
                let expected = if self.id == "extended" {
                    (112, 200)
                } else {
                    (0, 0)
                };
                check(
                    (dev.code(0xef)?, dev.code(0x59)?) == expected,
                    "scan assignment",
                )?;
            }
            "kbd_mode" => {
                let expected = match self.id.as_str() {
                    "ascii" | "guard" => K_XLATE,
                    "unicode" | "query" => K_UNICODE,
                    "keycode" => K_MEDIUMRAW,
                    "scancode" => K_RAW,
                    _ => return Err(error("unknown mode case")),
                };
                check(dev.mode()? == expected, "keyboard mode")?;
            }
            "showkey" => {
                let a = bu_sys::terminal_attributes(dev.0.as_fd())?;
                let b = self.attrs;
                check(
                    self.sent
                        && dev.mode()? == K_XLATE
                        && a.c_lflag == b.c_lflag
                        && a.c_iflag == b.c_iflag
                        && a.c_oflag == b.c_oflag
                        && a.c_cflag == b.c_cflag
                        && a.c_cc == b.c_cc,
                    "showkey did not restore terminal",
                )?;
            }
            _ => (),
        }
        Ok(())
    }

    pub fn restore(&mut self) -> io::Result<()> {
        self.armed = false;
        let dev = &self.dev;
        // Attempt each independent restoration even if another one fails.
        let mut result = Ok(());
        for (&(t, k), &v) in &self.saved.keys {
            if dev.entry(t, k).ok() != Some(v) {
                result = result.and(dev.bind(t, k, v));
            }
        }
        for (&i, text) in &self.saved.strings {
            if dev.string(i).as_ref().ok() != Some(text) {
                result = result.and(dev.set_string(i, text));
            }
        }
        if let Some(a) = &self.saved.accents {
            result = result.and(dev.set_accents(a));
        }
        for (scan, code) in SCANS.into_iter().zip(self.codes) {
            if dev.code(scan).ok() != Some(code) {
                result = result.and(assign(dev, scan, code));
            }
        }
        result = result.and(dev.set_mode(self.mode));
        result = result.and(bu_sys::set_terminal_attributes(
            dev.0.as_fd(),
            bu_sys::terminal::TCSANOW,
            &self.attrs,
        ));
        if dev.log_terminal().ok() != Some(self.log) {
            result = result.and(dev.set_log(self.log));
        }
        if dev.state().map(|s| s[0]).ok() != Some(self.foreground) {
            result = result.and(bu_vt::switch(&dev.0, self.foreground as u8));
        }
        result?;
        check(
            dev.mode()? == self.mode
                && dev.state()?[0] == self.foreground
                && dev.log_terminal()? == self.log,
            "console restoration",
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if self.armed {
            if let Err(e) = self.restore() {
                let _ = writeln!(io::stderr(), "keyboard restore: {e}");
            }
        }
    }
}

fn inject(keys: &[u16]) -> io::Result<()> {
    let caps: Vec<_> = keys
        .iter()
        .map(|&code| Capability {
            kind: kind::KEY,
            code,
            minimum: 0,
            maximum: 1,
        })
        .collect();
    let injector = Injector::create(&caps, false).map_err(os)?;
    let mut storage = [0; 512];
    let mut batch = Batch::new(&mut storage);
    for &code in keys {
        batch.event(kind::KEY, code, 1, 0).map_err(os)?;
        if code != key::LEFT_CTRL {
            batch.event(kind::KEY, code, 0, 0).map_err(os)?;
        }
    }
    if keys.contains(&key::LEFT_CTRL) {
        batch.event(kind::KEY, key::LEFT_CTRL, 0, 0).map_err(os)?;
    }
    batch.finish(0).map_err(os)?;
    injector.inject(&batch).map_err(os)?;
    Ok(())
}
