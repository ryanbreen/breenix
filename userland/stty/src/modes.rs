//! stty(1), GNU Coreutils manual §stty, termios(3). Mode masks and
//! character slots use the libbreenix TCGETS ABI and libc crate Linux
//! constants for both target architectures. Ordering, control defaults
//! and the save format follow the pinned bcapture --linux stty captures.
use libbreenix::termios::{cc, Termios};
use std::fmt::Write;

pub const CHARS: &[(&str, usize, u8)] = &[
    ("intr", cc::VINTR, 3),
    ("quit", cc::VQUIT, 28),
    ("erase", cc::VERASE, 127),
    ("kill", cc::VKILL, 21),
    ("eof", cc::VEOF, 4),
    ("eol", cc::VEOL, 0),
    ("eol2", cc::VEOL2, 0),
    ("swtch", 7, 0),
    ("start", cc::VSTART, 17),
    ("stop", cc::VSTOP, 19),
    ("susp", cc::VSUSP, 26),
    ("rprnt", 12, 18),
    ("werase", cc::VWERASE, 23),
    ("lnext", cc::VLNEXT, 22),
    ("discard", 13, 15),
    ("min", cc::VMIN, 1),
    ("time", cc::VTIME, 0),
];

// Within a word, one-bit names are reversible. Multi-bit fields select
// one numbered alternative, which may also clear the field.
// termios(3) control flags, libbreenix TCGETS layout.
const PARENB: u32 = 256;
const CSIZE: u32 = 48;
const CS8: u32 = 48;
const CREAD: u32 = 128;

const SERIAL_FORMAT: u32 = PARENB | CSIZE | CREAD;

// PTYs are eight-bit receivers without parity. Other changes, including
// PARODD, still take effect (see the oddp capture).
pub fn pty_settings(mut t: Termios) -> Termios {
    t.c_cflag = (t.c_cflag & !SERIAL_FORMAT) | CS8 | CREAD;
    t
}

#[test]
fn repairs_stale_pty_format() {
    // CS7 and parity at 38400 baud, with the receiver also off for raw.
    for (flags, settings) in [
        (0x1af, "cs8 -parenb"),
        (0x1af, "sane"),
        (0x12f, "raw"),
        (0x1af, "cs8"),
        (0x1af, "oddp"),
    ] {
        let original = Termios {
            c_cflag: flags,
            ..Termios::default()
        };
        let mut wanted = pty_settings(original);
        for word in settings.split_whitespace() {
            assert!(apply(&mut wanted, word));
        }
        let request = pty_settings(wanted);
        if settings == "oddp" {
            assert_eq!(request.c_cflag, 0x2bf);
            assert!(invalid_format(&wanted, &request));
        } else {
            assert_eq!(request.c_cflag, 0xbf, "{settings}");
            assert_eq!(wanted.c_cflag, request.c_cflag, "{settings}");
        }
    }
}

// bcapture --linux: with unchanged attributes, a rejected CS6, CS7,
// parity enable or receiver flag yields EINVAL. CS5 clears the size
// bits and is diagnosed by the ordinary readback comparison.
pub fn invalid_format(wanted: &Termios, actual: &Termios) -> bool {
    let changed = (wanted.c_cflag ^ actual.c_cflag) & SERIAL_FORMAT;
    changed & (PARENB | CREAD) != 0 || (changed & CSIZE != 0 && wanted.c_cflag & CSIZE != 0)
}

const CONTROL: &[(&str, u32)] = &[
    ("parenb", PARENB),
    ("parodd", 512),
    ("cmspar", 1 << 30),
    ("cs", CSIZE),
    ("hupcl", 1024),
    ("cstopb", 64),
    ("cread", CREAD),
    ("clocal", 2048),
    ("crtscts", 1 << 31),
];
const INPUT: &[(&str, u32)] = &[
    ("ignbrk", 1),
    ("brkint", 2),
    ("ignpar", 4),
    ("parmrk", 8),
    ("inpck", 16),
    ("istrip", 32),
    ("inlcr", 64),
    ("igncr", 128),
    ("icrnl", 256),
    ("ixon", 1024),
    ("ixoff", 4096),
    ("iuclc", 512),
    ("ixany", 2048),
    ("imaxbel", 8192),
    ("iutf8", 16384),
];
const OUTPUT: &[(&str, u32)] = &[
    ("opost", 1),
    ("olcuc", 2),
    ("ocrnl", 8),
    ("onlcr", 4),
    ("onocr", 16),
    ("onlret", 32),
    ("ofill", 64),
    ("ofdel", 128),
    ("nl", 256),
    ("cr", 1536),
    ("tab", 6144),
    ("bs", 8192),
    ("vt", 16384),
    ("ff", 32768),
];
const LOCAL: &[(&str, u32)] = &[
    ("isig", 1),
    ("icanon", 2),
    ("iexten", 32768),
    ("echo", 8),
    ("echoe", 16),
    ("echok", 32),
    ("echonl", 64),
    ("noflsh", 128),
    ("xcase", 4),
    ("tostop", 256),
    ("echoprt", 1024),
    ("echoctl", 512),
    ("echoke", 2048),
    ("flusho", 4096),
    ("extproc", 65536),
];
const GROUPS: [&[(&str, u32)]; 4] = [CONTROL, INPUT, OUTPUT, LOCAL];

fn base(name: &str) -> Option<u32> {
    match name {
        "cs" => Some(5),
        "nl" | "cr" | "tab" | "bs" | "vt" | "ff" => Some(0),
        _ => None,
    }
}

fn simple(t: &mut Termios, word: &str) -> bool {
    let mut off = word.starts_with('-');
    let name = match word.strip_prefix('-').unwrap_or(word) {
        "hup" => "hupcl",
        "tandem" => "ixoff",
        "crterase" => "echoe",
        "crtkill" => "echoke",
        "ctlecho" => "echoctl",
        "prterase" => "echoprt",
        "cbreak" => {
            off = !off;
            "icanon"
        }
        // The reference's decctlq requires an explicit start character.
        "decctlq" => {
            off = !off;
            "ixany"
        }
        other => other,
    };
    let flags = [
        &mut t.c_cflag,
        &mut t.c_iflag,
        &mut t.c_oflag,
        &mut t.c_lflag,
    ];
    for (group, bits) in GROUPS.into_iter().zip(flags) {
        for &(key, mask) in group {
            if let Some(first) = base(key) {
                if off {
                    continue;
                }
                let Some([digit]) = name.strip_prefix(key).map(str::as_bytes) else {
                    continue;
                };
                let shift = mask.trailing_zeros();
                let n = u32::from(*digit).wrapping_sub(u32::from(b'0') + first);
                if n > mask >> shift {
                    return false;
                }
                *bits = (*bits & !mask) | (n << shift);
            } else if name == key {
                if off {
                    *bits &= !mask;
                } else {
                    *bits |= mask;
                }
            } else {
                continue;
            }
            return true;
        }
    }
    false
}

pub fn apply(t: &mut Termios, word: &str) -> bool {
    let list = match word {
        "ek" | "dec" => {
            t.c_cc[cc::VERASE] = 127;
            t.c_cc[cc::VKILL] = 21;
            if word == "ek" {
                return true;
            }
            t.c_cc[cc::VINTR] = 3;
            "echoe echoctl echoke -ixany"
        }
        "crt" => "echoe echoctl echoke",
        "tabs" => "tab0",
        "-tabs" => "tab3",
        "evenp" | "parity" => "parenb -parodd cs7",
        "oddp" => "parenb parodd cs7",
        "-evenp" | "-oddp" | "-parity" => "-parenb cs8",
        "lcase" | "LCASE" => "xcase iuclc olcuc",
        "-lcase" | "-LCASE" => "-xcase -iuclc -olcuc",
        "litout" => "-parenb -istrip -opost cs8",
        "-litout" => "parenb istrip opost cs7",
        "pass8" => "-parenb -istrip cs8",
        "-pass8" => "parenb istrip cs7",
        "nl" => "-icrnl -onlcr",
        "-nl" => "icrnl -inlcr -igncr onlcr -ocrnl -onlret",
        "cooked" | "-raw" => {
            t.c_cc[cc::VEOF] = 4;
            t.c_cc[cc::VEOL] = 0;
            "brkint ignpar istrip icrnl ixon opost isig icanon"
        }
        "raw" | "-cooked" => {
            t.c_iflag = 0;
            t.c_cc[cc::VMIN] = 1;
            t.c_cc[cc::VTIME] = 0;
            "-icanon -opost -isig -xcase"
        }
        "sane" => {
            for &(_, slot, default) in CHARS {
                t.c_cc[slot] = default;
            }
            "cread -ignbrk brkint -inlcr -igncr icrnl icanon iexten echo echoe echok
            -echonl -noflsh -ixoff -iutf8 -iuclc -ixany imaxbel -xcase -olcuc -ocrnl
            opost -ofill onlcr -onocr -onlret nl0 cr0 tab0 bs0 vt0 ff0 isig -tostop
            -ofdel -echoprt echoctl echoke -extproc -flusho"
        }
        _ => return simple(t, word),
    };
    list.split_ascii_whitespace().all(|part| simple(t, part))
}

// termios(3) Bxxx rates. CBAUD and CIBAUD follow libbreenix::IoctlTermios.
const BAUD: u32 = 0x100f;
const RATES: &[u32] = &[
    0, 50, 75, 110, 134, 150, 200, 300, 600, 1200, 1800, 2400, 4800, 9600, 19200, 38400, 0, 57600,
    115200, 230400, 460800, 500000, 576000, 921600, 1000000, 1152000, 1500000, 2000000, 2500000,
    3000000, 3500000, 4000000,
];
pub fn rate(word: &str) -> Option<u32> {
    let n = match word {
        "134.5" => 134,
        "exta" => 19200,
        "extb" => 38400,
        "0" => 0,
        _ if matches!(word.as_bytes().first(), Some(b'1'..=b'9')) => word.parse().ok()?,
        _ => return None,
    };
    RATES.contains(&n).then_some(n)
}
pub fn set_rate(t: &mut Termios, n: u32) {
    let i = RATES.iter().position(|&v| v == n).unwrap() as u32;
    t.c_cflag = (t.c_cflag & !(BAUD | (BAUD << 16))) | if i < 16 { i } else { 0x1000 | (i - 16) };
}
pub fn speed(t: &Termios, verbose: bool) -> String {
    let decode = |bits: u32| RATES[((bits & 15) | ((bits & 0x1000) >> 8)) as usize];
    let input = decode(t.c_cflag >> 16);
    let output = decode(t.c_cflag);
    match (input == 0 || input == output, verbose) {
        (true, true) => format!("speed {output} baud;"),
        (true, false) => output.to_string(),
        (false, true) => format!("ispeed {input} baud; ospeed {output} baud;"),
        (false, false) => format!("{input} {output}"),
    }
}

pub fn save(t: &Termios) -> String {
    let mut text = format!(
        "{:x}:{:x}:{:x}:{:x}",
        t.c_iflag, t.c_oflag, t.c_cflag, t.c_lflag
    );
    for c in t.c_cc {
        let _ = write!(text, ":{c:x}");
    }
    text
}
pub fn restore(t: &mut Termios, value: &str) -> Option<()> {
    let mut fields = value.split(':');
    let mut next = || u32::from_str_radix(fields.next()?, 16).ok();
    let mut new = Termios {
        c_iflag: next()?,
        c_oflag: next()?,
        c_cflag: next()?,
        c_lflag: next()?,
        ..*t
    };
    for c in &mut new.c_cc {
        *c = next()?.try_into().ok()?;
    }
    if fields.next().is_some() {
        return None;
    }
    *t = new;
    Some(())
}
fn visible(c: u8) -> String {
    match c {
        0 => "<undef>".into(),
        1..=31 => format!("^{}", char::from(c + 64)),
        127 => "^?".into(),
        128 => "M-^@".into(),
        129.. => format!("M-{}", visible(c - 128)),
        _ => char::from(c).to_string(),
    }
}

pub fn report(t: &Termios, all: bool, rows: u16, cols: u16, width: usize) -> String {
    let mut out = String::new();
    let mut line = String::new();
    let mut word = |s: &str| {
        if !line.is_empty() && (s.is_empty() || line.len() + 1 + s.len() > width) {
            out.push_str(&line);
            out.push('\n');
            line.clear();
        }
        if !s.is_empty() {
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(s);
        }
    };
    word(&speed(t, true));
    if all {
        // The geometry and the noncanonical read limits each wrap as a
        // pair (bcapture --linux at 30 and 55 columns).
        word(&format!("rows {rows}; columns {cols};"));
    }
    word(&format!("line = {};", t.c_line));
    word("");
    for &(key, slot, default) in CHARS {
        let n = t.c_cc[slot];
        if !matches!(slot, cc::VMIN | cc::VTIME) && (all || n != default) {
            word(&format!("{key} = {};", visible(n)));
        }
    }
    if all || t.c_lflag & libbreenix::termios::lflag::ICANON == 0 {
        word(&format!(
            "min = {}; time = {};",
            t.c_cc[cc::VMIN],
            t.c_cc[cc::VTIME]
        ));
    }
    word("");
    let mut sane = *t;
    apply(&mut sane, "sane");
    let words = |t: &Termios| [t.c_cflag, t.c_iflag, t.c_oflag, t.c_lflag];
    for ((group, bits), normal) in GROUPS.into_iter().zip(words(t)).zip(words(&sane)) {
        for &(key, mask) in group {
            if !all && (bits ^ normal) & mask == 0 {
                continue;
            }
            if let Some(first) = base(key) {
                word(&format!(
                    "{key}{}",
                    first + ((bits & mask) >> mask.trailing_zeros())
                ));
            } else {
                word(&format!("{}{key}", if bits & mask == 0 { "-" } else { "" }));
            }
        }
        word("");
    }
    out
}

#[test]
fn plain_reports_deviations_by_group() {
    // bcapture --linux, 40x120 PTY: stty -echo -onlcr intr ^A -icanon clocal, then stty.
    let mut t = Termios::default();
    apply(&mut t, "sane");
    for mode in [
        "-brkint", "-imaxbel", "-echo", "-onlcr", "-icanon", "clocal",
    ] {
        assert!(apply(&mut t, mode));
    }
    t.c_cc[cc::VINTR] = 1;
    set_rate(&mut t, 38400);
    assert_eq!(report(&t, false, 40, 120, 120),
        "speed 38400 baud; line = 0;\nintr = ^A; min = 1; time = 0;\n-brkint -imaxbel\n-onlcr\n-icanon -echo\n");
}
