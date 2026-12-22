//! setleds(1): report and change the NumLock, CapsLock, and ScrollLock
//! settings of the console on standard input. The lights (KDGETLED and
//! KDSETLED) and the lock flags (KDGKBLED and KDSKBLED, current in bits 0 to
//! 2 and default in bits 4 to 6) are ioctl_kd(2)'s, sent by bu_sys::console.
//! Which settings each of -F, -D, and -L changes and reports, the report's
//! layout, and the exit statuses (64 for usage, 71 for a refused request)
//! follow the reference as recorded in suite/README.md.
#![forbid(unsafe_code)]
use bu_sys::console::{self, LED_CAPS, LED_NUM, LED_SCROLL};
use std::{
    ffi::OsString,
    fs::File,
    io::{self, ErrorKind, Write},
    os::{fd::AsFd, unix::ffi::OsStrExt},
    process::ExitCode,
};

const USAGE: u8 = 64;
const REFUSED: u8 = 71;
const HELP: &str = "Usage: setleds [-v] [-L] [-D] [-F] [{+|-}num] [{+|-}caps] [{+|-}scroll]
Report or change NumLock, CapsLock, and ScrollLock on the console that is
standard input. Without a setting, report them; +NAME sets and -NAME clears.

  -F, --flags     change the console's flags (the default)
  -D, --default   change the flags and their defaults, which a reset restores
  -L, --leds      change only the lights; alone, let them follow the flags again
  -v, --verbose   report the settings before and after the change
  -h, --help      show this help
  -V, --version   show the version";

/// A command line.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Request {
    pub default: bool,
    pub flags: bool,
    pub leds: bool,
    pub verbose: bool,
    /// Bits to set and to clear, in the lights' layout.
    pub set: u8,
    pub clear: u8,
    /// Whether any setting was named.
    pub change: bool,
}

#[derive(Debug, Eq, PartialEq)]
pub enum Parsed {
    Run(Request),
    Help,
    Version,
    /// The argument that is neither an option nor a setting.
    Unrecognized(OsString),
}

/// Read the words in order. -h and -V act where they stand, and options
/// are separate words with no abbreviations, as in the reference.
pub fn parse(args: &[OsString]) -> Parsed {
    let mut request = Request::default();
    for arg in args {
        match arg.as_bytes() {
            b"-D" | b"--default" => request.default = true,
            b"-F" | b"--flags" => request.flags = true,
            b"-L" | b"--leds" => request.leds = true,
            b"-v" | b"--verbose" => request.verbose = true,
            b"-h" | b"--help" => return Parsed::Help,
            b"-V" | b"--version" => return Parsed::Version,
            word => {
                let (clear, name) = match word {
                    [b'+', rest @ ..] => (false, rest),
                    [b'-', rest @ ..] => (true, rest),
                    rest => (false, rest),
                };
                let bit = match name {
                    b"num" => LED_NUM,
                    b"caps" => LED_CAPS,
                    b"scroll" => LED_SCROLL,
                    _ => return Parsed::Unrecognized(arg.clone()),
                };
                if clear {
                    request.clear |= bit;
                } else {
                    request.set |= bit;
                }
                request.change = true;
            }
        }
    }
    Parsed::Run(request)
}

/// The console's settings, as setleds reads and writes them.
pub trait Keyboard {
    fn flags(&self) -> io::Result<u8>;
    fn lights(&self) -> io::Result<u8>;
    fn set_flags(&self, flags: u8) -> io::Result<()>;
    fn set_lights(&self, lights: Option<u8>) -> io::Result<()>;
}

impl Keyboard for File {
    fn flags(&self) -> io::Result<u8> {
        console::lock_flags(self)
    }
    fn lights(&self) -> io::Result<u8> {
        console::lights(self)
    }
    fn set_flags(&self, flags: u8) -> io::Result<()> {
        console::set_lock_flags(self, flags)
    }
    fn set_lights(&self, lights: Option<u8>) -> io::Result<()> {
        console::set_lights(self, lights)
    }
}

/// A failure: the message after "setleds: ", and the exit status.
#[derive(Debug, Eq, PartialEq)]
pub struct Failure(pub String, pub u8);

fn refused(what: &str, e: &io::Error) -> Failure {
    Failure(format!("{what}: {}", bu_diag::file_error(e)), REFUSED)
}

fn line(label: &str, bits: u8) -> String {
    let state = |bit: u8| if bits & bit != 0 { "on " } else { "off" };
    format!(
        "{label}NumLock {}   CapsLock {}   ScrollLock {}\n",
        state(LED_NUM),
        state(LED_CAPS),
        state(LED_SCROLL)
    )
}

/// Carry out `request` on `keyboard`, writing reports to `out`.
pub fn run(
    request: &Request,
    keyboard: &impl Keyboard,
    out: &mut impl Write,
) -> Result<(), Failure> {
    // Lights alone need no flags. Breenix serves the lights (K56) but not
    // KDGKBLED yet, so there -L works and the flags wait on that need.
    let lights_only = request.leds && !request.default && !request.flags;
    let flags = match keyboard.flags() {
        Ok(flags) => Some(flags),
        Err(e) if lights_only && e.kind() == ErrorKind::Unsupported => None,
        Err(e) => return Err(refused("Unable to read keyboard flags", &e)),
    };
    let lights = keyboard.lights().map_err(|e| {
        refused(
            "Error reading current led setting. Maybe stdin is not a VT?: ioctl KDGETLED",
            &e,
        )
    })?;
    let current = flags.unwrap_or(0) & 0x07;
    let default = flags.unwrap_or(0) >> 4 & 0x07;
    let write = |out: &mut dyn Write, text: String| {
        out.write_all(text.as_bytes())
            .map_err(|e| Failure(bu_diag::file_error(&e), 1))
    };
    if !request.change {
        let every = !request.default && !request.flags && !request.leds;
        if every || request.default {
            write(out, line("Current default flags:  ", default))?;
        }
        if every || request.flags {
            write(out, line("Current flags:          ", current))?;
        }
        if every || request.leds {
            write(out, line("Current leds:           ", lights))?;
        }
        if request.leds {
            keyboard
                .set_lights(None)
                .map_err(|e| refused("ioctl KDSETLED", &e))?;
        }
        return Ok(());
    }
    let apply = |bits: u8| (bits & !request.clear | request.set) & 0x07;
    let change_current = !request.leds || request.flags;
    let new_current = if change_current {
        apply(current)
    } else {
        current
    };
    let new_default = if request.default {
        apply(default)
    } else {
        default
    };
    if change_current || request.default {
        keyboard
            .set_flags(new_default << 4 | new_current)
            .map_err(|e| refused("ioctl KDSKBLED", &e))?;
    }
    let new_lights = apply(lights);
    if request.leds {
        keyboard
            .set_lights(Some(new_lights))
            .map_err(|e| refused("ioctl KDSETLED", &e))?;
    }
    if request.verbose {
        if request.default {
            write(out, line("Old default flags:    ", default))?;
            write(out, line("New default flags:    ", new_default))?;
        }
        if change_current {
            write(out, line("Old flags:            ", current))?;
            write(out, line("New flags:            ", new_current))?;
        }
        if request.leds {
            write(out, line("Old leds:             ", lights))?;
            write(out, line("New leds:             ", new_lights))?;
        }
    }
    Ok(())
}

fn printed(result: io::Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(io::stderr(), "setleds: {}", bu_diag::file_error(&e));
            ExitCode::FAILURE
        }
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<OsString> = argv.skip(1).collect();
    let mut err = io::stderr().lock();
    let request = match parse(&args) {
        Parsed::Run(request) => request,
        Parsed::Help => return printed(bu_diag::stdout(|out| writeln!(out, "{HELP}"))),
        Parsed::Version => {
            return printed(bu_diag::print_version("setleds", env!("CARGO_PKG_VERSION")))
        }
        Parsed::Unrecognized(arg) => {
            let _ = err.write_all(b"setleds: Unrecognized argument: ");
            let _ = err.write_all(arg.as_bytes());
            let _ = writeln!(err, "\n{HELP}");
            return ExitCode::from(USAGE);
        }
    };
    let keyboard = match io::stdin().as_fd().try_clone_to_owned() {
        Ok(fd) => File::from(fd),
        Err(e) => {
            let _ = writeln!(err, "setleds: {}", bu_diag::file_error(&e));
            return ExitCode::from(REFUSED);
        }
    };
    let mut out = io::stdout().lock();
    match run(&request, &keyboard, &mut out)
        .and_then(|()| out.flush().map_err(|e| Failure(bu_diag::file_error(&e), 1)))
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure(message, status)) => {
            let _ = writeln!(err, "setleds: {message}");
            ExitCode::from(status)
        }
    }
}

#[cfg(test)]
mod tests;
