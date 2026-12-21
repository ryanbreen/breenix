//! fbset(1), fb.modes(5), xorg.conf(5) Monitor and Display sections,
//! and docs/console/contract.md §1.5. MODES publishes sizes and scale,
//! so only a database can supply dot clocks and sync intervals for X.
#![forbid(unsafe_code)]
#[cfg(test)]
mod tests;
use bu_sys::console::{self, Display};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
};

const HELP: &str = "Usage: fbset [-i] [-s] [-x] [-db FILE] [-fb DEVICE] [MODE]
Select a listed WIDTHxHEIGHT or a mode named in /etc/fb.modes.
  -i, --info     Include the display limits and available modes
  -s, --show     Print the mode after selection (default without MODE)
  -x, --xfree86  Write an X Modeline from database timings, or a Modes entry
  -db FILE       Read names and timings from FILE
  -fb DEVICE     Report this frame buffer device instead of the display
  -h, --help     Show this summary
";
// Breenix GPU scanout in gpu-abi, B8G8R8A8 and R8G8B8A8.
const DEPTH: u32 = 32;
const INVALID: &str = "invalid or unsupported mode description";
const UNKNOWN: &str = "unknown mode: ";
type Result<T> = std::result::Result<T, &'static str>;
#[derive(Default)]
struct Mode {
    size: (u32, u32),
    timings: Option<[u32; 7]>,
    high: [bool; 2],
}

impl Mode {
    fn modeline(&self) -> Option<String> {
        let (x, y) = self.size;
        let [ps, left, right, upper, lower, hs, vs] = self.timings?;
        if ps == 0 {
            return None;
        }
        // fb.modes uses picoseconds per pixel. X uses MHz and
        // absolute coordinates measured from the visible origin.
        let mhz = 1_000_000.0 / f64::from(ps);
        let h1 = x.checked_add(right)?;
        let h2 = h1.checked_add(hs)?;
        let ht = h2.checked_add(left)?;
        let v1 = y.checked_add(lower)?;
        let v2 = v1.checked_add(vs)?;
        let vt = v2.checked_add(upper)?;
        let [h, v] = self.high.map(|on| if on { '+' } else { '-' });
        Some(format!("Modeline \"{x}x{y}\" {mhz:.3} {x} {h1} {h2} {ht} {y} {v1} {v2} {vt} {h}HSync {v}VSync\n"))
    }
}

fn numbers<const N: usize>(data: &[u8]) -> Result<[u32; N]> {
    let mut fields = std::str::from_utf8(data)
        .map_err(|_| INVALID)?
        .split_ascii_whitespace();
    let mut values = [0; N];
    for value in &mut values {
        *value = fields.next().ok_or(INVALID)?.parse().map_err(|_| INVALID)?;
    }
    if fields.next().is_some() {
        return Err(INVALID);
    }
    Ok(values)
}

fn lookup(data: &[u8], name: &[u8]) -> Result<Mode> {
    let mut active = false;
    let mut mode = Mode::default();
    for line in data.split(|&b| b == b'\n') {
        let line = line
            .split(|&b| b == b'#')
            .next()
            .unwrap_or_default()
            .trim_ascii();
        let i = line
            .iter()
            .position(u8::is_ascii_whitespace)
            .unwrap_or(line.len());
        let value = line[i..].trim_ascii();
        match &line[..i] {
            b"mode" if !active => {
                active = value
                    .strip_prefix(b"\"")
                    .and_then(|s| s.strip_suffix(b"\""))
                    == Some(name);
            }
            _ if !active => continue,
            b"" => continue,
            b"geometry" => {
                let [x, y, vx, vy, depth] = numbers(value)?;
                if x == 0 || y == 0 || x != vx || y != vy || depth != DEPTH || mode.size != (0, 0) {
                    return Err(INVALID);
                }
                mode.size = (x, y);
            }
            b"timings" => mode.timings = Some(numbers(value)?),
            key @ (b"hsync" | b"vsync") => {
                mode.high[usize::from(key == b"vsync")] = match value {
                    b"high" => true,
                    b"low" => false,
                    _ => return Err(INVALID),
                }
            }
            b"endmode" if value.is_empty() && mode.size != (0, 0) => {
                if mode.timings.is_some_and(|t| t[0] != 0) && mode.modeline().is_none() {
                    return Err(INVALID);
                }
                return Ok(mode);
            }
            b"rgba" | b"accel" | b"nonstd" | b"grayscale" => {}
            b"laced" | b"double" if value == b"false" => {}
            _ => return Err(INVALID),
        }
    }
    Err(if active { INVALID } else { UNKNOWN })
}

fn fail(message: &str, value: &OsStr) -> ! {
    let mut msg = OsString::from(message);
    msg.push(value);
    bu_run::fail("fbset", msg, 1)
}
fn modes() -> Display {
    console::display().unwrap_or_else(|e| bu_run::fail("fbset", e.to_string(), 1))
}
fn output(text: &str) {
    if let Err(e) = io::stdout().lock().write_all(text.as_bytes()) {
        bu_run::fail("fbset", bu_run::file_error(&e), 1)
    }
}
pub fn main(argv: impl Iterator<Item = OsString>) -> std::process::ExitCode {
    run(argv);
    std::process::ExitCode::SUCCESS
}

/// fb(4): a frame buffer device, as -fb names it. Breenix's display is
/// reached through the GPU instead.
fn device(path: &OsStr) -> console::Screen {
    let file = fs::File::open(path).unwrap_or_else(|e| {
        let mut msg = OsString::from("open ");
        msg.push(path);
        msg.push(": ");
        msg.push(bu_run::file_error(&e));
        bare(msg)
    });
    console::screen(&file).unwrap_or_else(|e| {
        bare(format!(
            "ioctl FBIOGET_VSCREENINFO: {}",
            bu_run::file_error(&e)
        ))
    })
}

/// The reference prints device failures without its name.
fn bare(message: impl AsRef<OsStr>) -> ! {
    let mut line = message.as_ref().as_bytes().to_vec();
    line.push(b'\n');
    let _ = io::stderr().lock().write_all(&line);
    std::process::exit(1)
}

fn run(argv: impl Iterator<Item = OsString>) {
    let (mut show, mut info, mut xfree) = (false, false, false);
    let (mut db, mut fb, mut name) = (None, None, None);
    let mut args = argv.skip(1);
    let mut options = true;
    while let Some(word) = args.next() {
        match if options { word.as_bytes() } else { b"" } {
            b"--" => options = false,
            b"-i" | b"--info" => info = true,
            b"-s" | b"--show" => show = true,
            b"-x" | b"--xfree86" => xfree = true,
            flag @ (b"-db" | b"-fb") => {
                let value = args.next().unwrap_or_else(|| {
                    let mut msg = OsString::from(&word);
                    msg.push(" needs a file");
                    bu_run::fail("fbset", msg, 1)
                });
                if flag == b"-db" {
                    db = Some(value)
                } else {
                    fb = Some(value)
                }
            }
            b"-h" | b"--help" => {
                return bu_diag::stdout(|out| out.write_all(HELP.as_bytes()))
                    .unwrap_or_else(|e| bu_run::fail("fbset", e.to_string(), 1))
            }
            b"--version" => {
                return bu_diag::print_version("fbset", env!("CARGO_PKG_VERSION"))
                    .unwrap_or_else(|e| bu_run::fail("fbset", e.to_string(), 1))
            }
            b"-t" | b"--timings" | b"-pixclock" | b"-left" | b"-right" | b"-upper" | b"-lower"
            | b"-hslen" | b"-vslen" | b"-hsync" | b"-vsync" | b"-csync" | b"-gsync"
            | b"-extsync" | b"-sync" | b"-bcast" | b"-laced" | b"-double" => bu_run::fail(
                "fbset",
                "the GPU sets whole modes, not individual timings",
                1,
            ),
            arg if arg.starts_with(b"-") => fail("unknown option: ", &word),
            _ if name.is_some() => fail("extra mode: ", &word),
            _ => name = Some(word),
        }
    }
    // Breenix's display is its GPU's (docs/gui/gpu-abi.md). Other hosts, and
    // -fb on any host, use a frame buffer device.
    if fb.is_some() || !cfg!(target_os = "breenix") {
        let path = fb.unwrap_or_else(|| OsString::from("/dev/fb0"));
        return framebuffer(&path, device(&path), name, info, xfree);
    }
    let mut list = modes();
    let mut selected = None;
    if name.is_some() || xfree {
        let path = db.as_deref().unwrap_or(OsStr::new("/etc/fb.modes"));
        let data = match fs::read(path) {
            Ok(data) => data,
            Err(e) if db.is_none() && e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                let mut msg = path.to_owned();
                msg.push(": ");
                msg.push(bu_run::file_error(&e));
                bu_run::fail("fbset", msg, 1)
            }
        };
        let current = list.current_mode();
        let default = OsString::from(format!("{}x{}", current.width, current.height));
        let key = name.as_deref().unwrap_or(&default);
        selected = match lookup(&data, key.as_bytes()) {
            Ok(mode) => Some(mode),
            Err(UNKNOWN) if db.is_none() || name.is_none() => None,
            Err(UNKNOWN) => fail(UNKNOWN, key),
            Err(e) => bu_run::fail("fbset", e, 1),
        };
        if name.is_some() {
            let index = list
                .modes
                .iter()
                .position(|m| {
                    selected.as_ref().map_or_else(
                        || key == OsStr::new(&format!("{}x{}", m.width, m.height)),
                        |mode| mode.size == (m.width, m.height),
                    )
                })
                .unwrap_or_else(|| fail(UNKNOWN, key));
            if let Err(e) = console::set_display_mode(index) {
                bu_run::fail("fbset", e.to_string(), 1)
            }
            list = modes();
            if list.current != index {
                bu_run::fail("fbset", "mode change did not take effect", 1)
            }
        }
    }
    let m = list.current_mode();
    let (w, h) = (m.width, m.height);
    if xfree {
        let line = selected
            .filter(|mode| mode.size == (w, h))
            .and_then(|mode| mode.modeline());
        output(&line.unwrap_or_else(|| format!("Modes \"{w}x{h}\"\n")));
    } else if name.is_none() || show || info {
        output(&format!(
            "mode \"{w}x{h}\"\n    geometry {w} {h} {w} {h} {DEPTH}\nendmode\n"
        ));
    }
    if info {
        output(&format!(
            "Frame buffer: Breenix GPU\nMaximum: {}x{}\nScale: {}\nModes:",
            list.max_width, list.max_height, m.scale
        ));
        for mode in &list.modes {
            output(&format!(" {}x{}", mode.width, mode.height));
        }
        output("\n");
    }
}

/// A frame buffer device reports its geometry. It takes no mode selection
/// from fbset here.
fn framebuffer(
    path: &OsStr,
    screen: console::Screen,
    name: Option<OsString>,
    info: bool,
    xfree: bool,
) {
    if let Some(name) = name {
        let mut msg = OsString::from("cannot select ");
        msg.push(&name);
        msg.push(": a frame buffer device's mode is not set here");
        bu_run::fail("fbset", msg, 1)
    }
    let console::Screen {
        width: w,
        height: h,
        virtual_width: vw,
        virtual_height: vh,
        depth,
    } = screen;
    if xfree {
        output(&format!("Modes \"{w}x{h}\"\n"));
    } else {
        output(&format!(
            "mode \"{w}x{h}\"\n    geometry {w} {h} {vw} {vh} {depth}\nendmode\n"
        ));
    }
    if info {
        let mut line = b"Frame buffer: ".to_vec();
        line.extend_from_slice(path.as_bytes());
        line.push(b'\n');
        if let Err(e) = io::stdout().lock().write_all(&line) {
            bu_run::fail("fbset", bu_run::file_error(&e), 1)
        }
    }
}
