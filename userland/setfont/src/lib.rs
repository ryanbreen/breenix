//! setfont(8), with the Breenix reset operation in console contract §1.5.
#![forbid(unsafe_code)]
mod format;
#[cfg(test)]
mod tests;
use bu_opt::{Arg::*, Spec};
use bu_vt::{checked, font::Font};
use format::{decode, encode, text_map};
use std::{
    ffi::OsStr,
    fs,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
};

const HELP: &str = "Usage: setfont [OPTIONS] [FONT]
Load a raw or PSF bitmap. Run without options or FONT to reset.
Saving or mapping alone keeps the current typeface.
  FONT       File, breen-8x12, or breen-8x16
  -C DEVICE  Choose the terminal (default /dev/tty0)
  -hN        Display N rows per glyph (1 through 32)
  -u MAP     Override the Unicode table, or use none to omit it
  -o FILE    Save the previous font without its table
  -O FILE    Save the previous font with its table
  -R         Restore the built-in typeface
  --license  Display the embedded fonts' license
  --help     Display this summary
";

fn fail(message: &str) -> ! {
    bu_run::fail("setfont", message, 1)
}
fn valid<T>(r: Result<T, &str>) -> T {
    r.unwrap_or_else(|e| fail(e))
}
fn read(path: &OsStr) -> Vec<u8> {
    checked("setfont", path, fs::read(path))
}

fn load(path: &OsStr) -> Font {
    match fs::read(path) {
        Ok(bytes) => valid(decode(&bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => match path.as_bytes() {
            b"breen-8x12" | b"breen-8x12.psf" => {
                valid(decode(include_bytes!("../fonts/breen-8x12.psf")))
            }
            b"breen-8x16" | b"breen-8x16.psf" => {
                valid(decode(include_bytes!("../fonts/breen-8x16.psf")))
            }
            _ => checked("setfont", path, Err(e)),
        },
        Err(e) => checked("setfont", path, Err(e)),
    }
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    run(argv);
    std::process::ExitCode::SUCCESS
}

fn run(argv: impl Iterator<Item = std::ffi::OsString>) {
    let specs = [
        Spec::new("font-height", None, Required),
        Spec::new("", Some('h'), Optional),
        Spec::new("unicodemap", Some('u'), Required),
        Spec::new("consolemap", Some('m'), Required),
        Spec::new("double", Some('d'), Flag),
        Spec::new("output-font", Some('o'), Required),
        Spec::new("output-fullfont", Some('O'), Required),
        Spec::new("reset", Some('R'), Flag),
        bu_vt::DEVICE,
        Spec::new("help", None, Flag),
        Spec::new("license", None, Flag),
        Spec::new("version", Some('V'), Flag),
    ];
    let args: Vec<_> = argv.skip(1).collect();
    let mut device = None;
    let mut height = None;
    let mut map = None;
    let mut reset = false;
    let mut saves = Vec::new();
    let parsed = bu_opt::parse_native(&specs, &args, false, |_| false)
        .unwrap_or_else(|e| bu_run::fail("setfont", e, 1));
    for opt in parsed.options {
        match opt.name {
            "help" => return help(),
            "version" => {
                return bu_diag::print_version("setfont", env!("CARGO_PKG_VERSION"))
                    .unwrap_or_else(|e| bu_run::fail("setfont", e.to_string(), 1))
            }
            "license" => return output(include_str!("../fonts/LICENSE-DejaVu")),
            "console" => device = opt.value,
            "reset" => reset = true,
            "" if opt.value.is_none() => return help(),
            "font-height" | "" => {
                height = Some(
                    opt.value
                        .and_then(OsStr::to_str)
                        .and_then(|s| s.parse::<u16>().ok())
                        .filter(|n| (1..=32).contains(n))
                        .unwrap_or_else(|| fail("height must be between 1 and 32")),
                )
            }
            "unicodemap" => map = opt.value,
            "output-font" | "output-fullfont" => {
                saves.push((opt.value.unwrap(), opt.name == "output-fullfont"))
            }
            "consolemap" => fail("the console has no byte map"),
            "double" => fail("the font ioctl only accepts 8-pixel-wide glyphs"),
            _ => unreachable!(),
        }
    }
    let mut next = match parsed.operands.as_slice() {
        [] if !reset && (map.is_some() || !saves.is_empty()) => None,
        [] => Some(Font::default()),
        [file] if !reset => Some(load(file)),
        _ => fail("expected one font or a reset"),
    };
    if let Some(n) = height {
        let font = next
            .as_mut()
            .filter(|f| !f.rows.is_empty())
            .unwrap_or_else(|| fail("a height requires a bitmap font"));
        font.height = n;
    }
    // tty0 follows VT switches (§1.1). Pin the foreground
    // number so a VT switch cannot put the map on a different terminal.
    let mut fd = bu_vt::control(device);
    if device.is_none_or(|path| path == "/dev/tty0") {
        let n = checked("setfont", "foreground", bu_vt::state(&fd)).0;
        let path = format!("/dev/tty{n}");
        fd = checked("setfont", &path, bu_vt::open(&path, false));
    }
    let old = checked("setfont", "console", Font::read(&fd));
    let pairs = map.filter(|path| *path != "none").map(|path| {
        let font = next.as_ref().unwrap_or(&old);
        let slots = if font.rows.is_empty() {
            512
        } else {
            font.rows.len()
        };
        valid(text_map(&read(path), slots))
    });
    for (path, full) in saves {
        let bytes = valid(encode(&old, full));
        checked("setfont", path, fs::write(path, bytes));
    }
    let Some(mut next) = next else {
        if let Some(pairs) = pairs {
            checked("setfont", "console", Font::set_map(&fd, &pairs));
        }
        return;
    };
    if map.is_some() {
        next.map = pairs.unwrap_or_default();
    }
    if let Err(e) = next.install(&fd) {
        // PIO_FONTX can succeed before PIO_UNIMAP fails.
        if !next.map.is_empty()
            && Font::read(&fd).is_ok_and(|f| {
                f.rows == next.rows && f.height == next.height && f.map.is_empty() && f != old
            })
        {
            checked("setfont", "restore previous font", old.install(&fd));
        }
        checked::<()>("setfont", "console", Err(e));
    }
}

fn help() {
    bu_diag::stdout(|out| out.write_all(HELP.as_bytes())).unwrap_or_else(|e| fail(&e.to_string()))
}

fn output(text: &str) {
    checked(
        "setfont",
        "stdout",
        io::stdout().lock().write_all(text.as_bytes()),
    )
}
