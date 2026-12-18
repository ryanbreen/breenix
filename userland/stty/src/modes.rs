//! GNU Coreutils manual §stty. Ordering and defaults follow bcapture
//! --linux. Only the host table knows the masks and character indices.
#[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "linux"))]
pub use bu_sys::terminal::DISABLED;
use bu_sys::terminal::{cc, Termios};
#[cfg(target_os = "linux")]
use bu_sys::terminal::{cc::VSWTC, BAUD, RATES};
#[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "linux"))]
use bu_sys::terminal::{CONTROL, INPUT, LOCAL, OUTPUT, TAB_BITS};
#[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "linux"))]
use cc::{VDISCARD, VREPRINT};
#[cfg(not(any(target_os = "macos", target_os = "freebsd", target_os = "linux")))]
#[path = "breenix.rs"]
mod breenix;
#[cfg(not(any(target_os = "macos", target_os = "freebsd", target_os = "linux")))]
pub use breenix::*;
use std::fmt::Write;

pub const CHARS: &[(&str, usize, u8)] = &[
    ("intr", cc::VINTR, 3),
    ("quit", cc::VQUIT, 28),
    ("erase", cc::VERASE, 127),
    ("kill", cc::VKILL, 21),
    ("eof", cc::VEOF, 4),
    ("eol", cc::VEOL, DISABLED),
    ("eol2", cc::VEOL2, DISABLED),
    #[cfg(not(any(target_os = "macos", target_os = "freebsd")))]
    ("swtch", VSWTC, DISABLED),
    ("start", cc::VSTART, 17),
    ("stop", cc::VSTOP, 19),
    ("susp", cc::VSUSP, 26),
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    ("dsusp", cc::VDSUSP, DISABLED),
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    ("status", cc::VSTATUS, DISABLED),
    ("rprnt", VREPRINT, 18),
    ("werase", cc::VWERASE, 23),
    ("lnext", cc::VLNEXT, 22),
    ("discard", VDISCARD, 15),
    ("min", cc::VMIN, 1),
    ("time", cc::VTIME, 0),
];

// Within a word, one-bit names are reversible. Multi-bit fields select
// one numbered alternative, which may also clear the field.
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
                let value = if key == "tab" {
                    #[cfg(target_os = "freebsd")]
                    if matches!(n, 1 | 2) {
                        return false;
                    }
                    // macOS uses a separate expansion bit for tab3.
                    let Some(&v) = TAB_BITS.get(n as usize) else {
                        return false;
                    };
                    v
                } else if n <= mask >> shift {
                    n << shift
                } else {
                    return false;
                };
                *bits = (*bits & !mask) | value;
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
            t.c_cc[cc::VEOL] = DISABLED;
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
    list.split_ascii_whitespace().all(|part| {
        // FreeBSD has no fill or delay fields. Its PTY ignores EXTPROC
        // changes through tcsetattr. Only the group reset omits these.
        #[cfg(target_os = "freebsd")]
        if word == "sane"
            && matches!(
                part,
                "-ofill" | "-ofdel" | "nl0" | "cr0" | "bs0" | "vt0" | "ff0" | "-extproc"
            )
        {
            return true;
        }
        // These groups clear obsolete translation flags where they exist.
        // Explicit requests for a missing flag still fail.
        if cfg!(any(target_os = "macos", target_os = "freebsd"))
            && matches!(word, "raw" | "-cooked" | "sane")
            && matches!(part, "-xcase" | "-iuclc" | "-olcuc")
        {
            return true;
        }
        simple(t, part)
    })
}

// Accepted baud operands, expressed directly as decimal rates on macOS.
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
const RATES: &[u32] = &[
    0, 50, 75, 110, 134, 150, 200, 300, 600, 1200, 1800, 2400, 4800, 7200, 9600, 14400, 19200,
    28800, 38400, 57600, 76800, 115200, 230400, 460800, 500000, 576000, 921600, 1000000, 1152000,
    1500000, 2000000, 2500000, 3000000, 3500000, 4000000,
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
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
pub fn set_rate(t: &mut Termios, n: u32) {
    t.c_ispeed = n;
    t.c_ospeed = n;
}
#[cfg(not(any(target_os = "macos", target_os = "freebsd")))]
pub fn set_rate(t: &mut Termios, n: u32) {
    let i = RATES.iter().position(|&v| v == n).unwrap() as u32;
    t.c_cflag = (t.c_cflag & !(BAUD | (BAUD << 16))) | if i < 16 { i } else { 0x1000 | (i - 16) };
}
pub fn speed(t: &Termios, verbose: bool) -> String {
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    let (input, output) = (t.c_ispeed, t.c_ospeed);
    #[cfg(not(any(target_os = "macos", target_os = "freebsd")))]
    let (input, output) = {
        let decode = |bits: u32| RATES[((bits & 15) | ((bits & 0x1000) >> 8)) as usize];
        (decode(t.c_cflag >> 16), decode(t.c_cflag))
    };
    match (input == 0 || input == output, verbose) {
        (true, true) => format!("speed {output} baud;"),
        (true, false) => output.to_string(),
        (false, true) => format!("ispeed {input} baud; ospeed {output} baud;"),
        (false, false) => format!("{input} {output}"),
    }
}

#[cfg(any(target_os = "macos", target_os = "freebsd"))]
const SAVED_SLOTS: usize = bu_sys::terminal::NATIVE_NCCS;
#[cfg(not(any(target_os = "macos", target_os = "freebsd")))]
const SAVED_SLOTS: usize = cc::NCCS;

pub fn save(t: &Termios) -> String {
    let mut text = format!(
        "{:x}:{:x}:{:x}:{:x}",
        t.c_iflag, t.c_oflag, t.c_cflag, t.c_lflag
    );
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    let _ = write!(text, ":{:x}:{:x}", t.c_ispeed, t.c_ospeed);
    for c in &t.c_cc[..SAVED_SLOTS] {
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
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    {
        new.c_ispeed = next()?;
        new.c_ospeed = next()?;
    }
    for c in &mut new.c_cc[..SAVED_SLOTS] {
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
        0 => "^@".into(),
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
            let value = if n == DISABLED {
                "<undef>".to_owned()
            } else {
                visible(n)
            };
            word(&format!("{key} = {value};"));
        }
    }
    if all || t.c_lflag & bu_sys::terminal::lflag::ICANON == 0 {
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
            if key == "tab" {
                let n = TAB_BITS.iter().position(|&v| v == bits & mask).unwrap_or(3);
                word(&format!("tab{n}"));
            } else if let Some(first) = base(key) {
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
