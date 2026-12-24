//! Privileged text-console cases. The supervisor owns restoration outside
//! the process group that execute() terminates on a timeout. See the
//! Breenix console contract §§1, 3, 4.1 and 9.3.
use bu_case::Case;
use bu_vt as vt;
use libbreenix::{
    input::{key, kind, Batch, Capability, Injector},
    io as sys,
    types::Fd,
};
use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
    process::{Command, ExitCode},
};

pub(crate) fn check(ok: bool, msg: &str) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(io::Error::other(msg))
    }
}

fn screen(n: u8, mark: &str) -> io::Result<bool> {
    Ok(fs::read(format!("/dev/vcs{n}"))?
        .windows(mark.len())
        .any(|s| s == mark.as_bytes()))
}

fn write(path: &str, mark: &str) -> io::Result<()> {
    let mut fd = vt::open(path, false)?;
    write!(fd, "\r\n{mark}\r\n")
}

// Executed on the new VT by openvt. Inject only after checking ownership,
// stdin, stdout, stderr, and the foreground in the child itself.
fn keys() -> io::Result<()> {
    let dev = fs::metadata("/dev/tty8")?.rdev();
    check(
        vt::state(&vt::open("/dev/tty0", false)?)?.0 == 8,
        "not foreground",
    )?;
    check(
        libbreenix::termios::tcgetsid(Fd::STDIN).map_err(os)? as u32 == std::process::id(),
        "wrong controlling tty",
    )?;
    for fd in [0, 1, 2] {
        let st = libbreenix::fs::fstat(Fd::from_raw(fd)).map_err(os)?;
        check(st.st_rdev == dev, "wrong standard descriptor")?;
    }
    let caps = [key::A, key::ENTER].map(|code| Capability {
        kind: kind::KEY,
        code,
        minimum: 0,
        maximum: 1,
    });
    let keyboard = Injector::create(&caps, false).map_err(os)?;
    let mut bytes = [0; 256];
    let mut batch = Batch::new(&mut bytes);
    for cap in caps {
        for value in [1, 0] {
            batch.event(kind::KEY, cap.code, value, 0).map_err(os)?;
        }
    }
    batch.finish(0).map_err(os)?;
    keyboard.inject(&batch).map_err(os)?;
    let mut poll = [sys::PollFd::new(Fd::STDIN, sys::poll_events::POLLIN)];
    check(
        sys::poll(&mut poll, 2000).map_err(os)? == 1,
        "keyboard timeout",
    )?;
    let mut line = [0; 2];
    io::stdin().read_exact(&mut line)?;
    check(&line == b"a\n", "keyboard input")?;
    println!("\rVT-STDOUT");
    eprintln!("\rVT-STDERR");
    Ok(())
}

fn os(libbreenix::error::Error::Os(e): libbreenix::error::Error) -> io::Error {
    io::Error::from_raw_os_error(e as i32)
}

pub fn probe(argv: &[OsString]) -> Option<ExitCode> {
    let mut args = argv.iter();
    let name = args.next()?;
    if name == "-supervisor" && args.len() == 0 {
        println!("\rVT-LOGIN");
        return Some(ExitCode::SUCCESS);
    }
    if args.next()? != "__vt-probe" {
        return None;
    }
    let bytes =
        args.next()?.as_bytes() == b"-\xff" && env::var_os("VT_BYTES")?.as_bytes() == b"\xff";
    Some(if bytes && keys().is_ok() {
        23.into()
    } else {
        ExitCode::FAILURE
    })
}

pub struct Console<'a> {
    display: Option<crate::display::Display<'a>>,
    mode: &'a str,
    program: &'a Path,
    control: File,
    active: u8,
    log: u8,
}

impl<'a> Console<'a> {
    pub fn prepare(
        case: &'a Case,
        program: &'a Path,
        args: &mut [OsString],
        scratch: &'a Path,
        golden: &mut bu_case::Goldens,
    ) -> io::Result<Option<Self>> {
        let Some(mode) = case.env.get("BTEST_CONSOLE") else {
            return Ok(None);
        };
        check(
            case.env.get("BTEST_ROOT").is_some_and(|s| s == "1")
                && case.script.is_none()
                && !case.env.contains_key("BTEST_VT")
                && !case.env.contains_key("BTEST_TERMINAL"),
            "expected privileged console case",
        )?;
        let control = vt::open("/dev/tty0", false)?;
        let (active, mask) = vt::state(&control)?;
        let log = vt::log(&control)?;
        // The login VTs must be held and the two spares idle. In particular
        // the untargeted release must preserve login screens (contract §4.1).
        check(
            active <= 6 && log <= 6 && mask == (1..=6).fold(0, |mask, n| mask | (1 << n)),
            "need six login terminals and two idle spares",
        )?;
        let display = if mode == "display" {
            Some(crate::display::Display::prepare(
                case, program, active, scratch, args, golden,
            )?)
        } else {
            None
        };
        for arg in args {
            if arg == "{probe}" {
                *arg = env::current_exe()?.into_os_string()
            }
        }
        Ok(Some(Self {
            display,
            control,
            active,
            log,
            mode: mode.to_str().ok_or(io::ErrorKind::InvalidInput)?,
            program,
        }))
    }

    pub fn run<T>(
        &self,
        execute: impl FnOnce() -> Result<T, String>,
    ) -> Result<Result<T, String>, String> {
        self.exercise(execute)
            .map_err(|e| format!("console {}: {e}", self.mode))
    }

    fn exercise<T>(
        &self,
        execute: impl FnOnce() -> Result<T, String>,
    ) -> io::Result<Result<T, String>> {
        let fd = &self.control;
        let saved_mode = vt::keyboard_mode(fd)?;
        let entries = [vt::key(fd, key::A as u8)?, vt::key(fd, key::ENTER as u8)?];
        let mut installed = false;
        let mut spare = None;
        let marker = format!("vt-{}-{}", std::process::id(), self.mode);
        let result = (|| {
            match self.mode {
                "held" | "direct" | "log" => spare = Some(vt::open("/dev/tty7", true)?),
                "unused" | "keep" | "release" => {
                    write("/dev/tty7", &marker)?;
                    write("/dev/tty8", &marker)?;
                    check(
                        screen(7, &marker)? && screen(8, &marker)?,
                        "missing setup text",
                    )?;
                    if self.mode == "unused" {
                        spare = Some(vt::open("/dev/tty8", true)?)
                    }
                }
                "route" | "reset" | "routed" => {
                    let target = vt::open("/dev/tty7", true)?;
                    // EBUSY here leaves an existing redirect untouched.
                    vt::redirect(&target)?;
                    if self.mode == "route" {
                        vt::redirect(fd)?
                    }
                    installed = true;
                    spare = Some(target);
                }
                "follow" | "unchanged" => vt::set_log(fd, 2)?,
                "root" => check(
                    fs::metadata(format!("/dev/tty{}", self.active))?.uid() == 0,
                    "foreground owned by a user",
                )?,
                "keys" | "first" | "display" => {}
                _ => return Err(io::Error::other("unknown console case")),
            }
            let result = if let Some(display) = &self.display {
                display.run(execute)?
            } else {
                execute()
            };
            check(vt::state(fd)?.0 == self.active, "foreground changed")?;
            match self.mode {
                "keys" => check(
                    screen(8, "VT-STDOUT")? && screen(8, "VT-STDERR")?,
                    "missing child output",
                )?,
                "first" => check(screen(7, "VT-LOGIN")?, "missing login shell output")?,
                "direct" => check(screen(7, "DIRECT")?, "missing exec output")?,
                "release" | "unused" | "keep" => {
                    for n in [7, 8] {
                        if self.mode == "keep" || (n == 8 && self.mode == "unused") {
                            check(screen(n, &marker)?, "cleared a retained terminal")?;
                        } else {
                            // Contract §4.1: no activation of a freed spare.
                            check(
                                vt::switch(fd, n).is_err_and(|e| {
                                    e.raw_os_error() == Some(libbreenix::errno::Errno::ENXIO as i32)
                                }),
                                "terminal still allocated",
                            )?;
                        }
                    }
                }
                "route" | "reset" | "routed" => {
                    for (path, n) in [("/dev/console", 1), ("/dev/tty0", self.active)] {
                        let text = format!("{marker}-{path}");
                        write(path, &text)?;
                        let routed = self.mode != "reset";
                        check(
                            screen(7, &text)? == routed && screen(n, &text)? != routed,
                            "incorrect console destination",
                        )?;
                    }
                }
                "log" => {
                    check(vt::log(fd)? == 7, "wrong log terminal")?;
                    writeln!(vt::open("/dev/kmsg", false)?, "<3>{marker}")?;
                    check(screen(7, &marker)?, "missing log record")?;
                }
                "follow" => check(vt::log(fd)? == 0, "log not following foreground")?,
                "unchanged" => check(vt::log(fd)? == 2, "log terminal changed")?,
                _ => {}
            }
            Ok(result)
        })();
        // Continue cleanup after a restoration error. Only these key
        // positions are exercised.
        let mut restored = Ok(());
        if installed {
            if self.mode == "route" {
                restored = restored.and(
                    Command::new(self.program)
                        .arg("--reset")
                        .status()
                        .and_then(|s| check(s.success(), "setconsole reset")),
                );
            }
            restored = restored.and(vt::redirect(fd));
        }
        drop(spare);
        restored = restored.and(vt::set_log(fd, self.log));
        restored = restored.and(vt::switch(fd, self.active));
        restored = restored.and(vt::keyboard_mode(fd).and_then(|now| {
            if now == saved_mode {
                Ok(())
            } else {
                vt::restore_mode(fd, saved_mode)
            }
        }));
        for entry in entries {
            restored = restored.and(vt::key(fd, entry.index).and_then(|now| {
                if now == entry {
                    Ok(())
                } else {
                    vt::restore_key(fd, &entry)
                }
            }));
        }
        if self.display.is_none() {
            for n in [7, 8] {
                restored = restored.and(vt::release(fd, n));
            }
        }
        restored?;
        check(
            vt::state(fd)?.0 == self.active && vt::log(fd)? == self.log,
            "console restoration failed",
        )?;
        result
    }
}
