//! Breenix console contract §5, bterm (libvt), console_codes(4) and
//! terminfo(5). Names, defaults and compiled-entry indices from the
//! existing tput and reset descriptions and their Linux captures.
pub struct Entry {
    pub name: &'static str,
    pub colors: u16,
    pub rows: u16,
    pub init: &'static [u8],
}
pub fn entry(term: &str) -> Option<Entry> {
    let (name, colors) = match term {
        "bterm" => ("Breenix graphical terminal", 256),
        "breenix" => ("Breenix console", 256),
        "xterm-256color" => ("xterm with 256 colors", 256),
        "xterm" | "xterm-color" => ("xterm terminal emulator (X Window System)", 8),
        "screen" | "tmux" => ("VT 100/ANSI X3.64 virtual terminal", 8),
        "screen-256color" | "tmux-256color" => {
            ("VT 100/ANSI X3.64 virtual terminal with 256 colors", 256)
        }
        "linux" => ("Linux console", 8),
        "ansi" => ("ansi/pc-term compatible with color", 8),
        "vt100" => ("DEC VT100 (w/advanced video)", 0),
        "dumb" => ("80-column dumb tty", 0),
        name if name.starts_with("xterm-") => ("xterm terminal emulator (X Window System)", 8),
        _ => return None,
    };
    Some(Entry {
        name,
        colors,
        rows: 24,
        init: if term == "dumb" {
            b""
        } else {
            b"\x1b(B\x1b[m\x1b[?25h"
        },
    })
}

/// Return the terminfo string index, parameter count and built-in template.
/// A compiled entry, when supplied by tput, uses only the first two fields.
pub fn capability(code: &str, clear: &'static [u8]) -> Option<(usize, usize, &'static [u8])> {
    let cap: (usize, usize, &[u8]) = match code {
        "clear" => (5, 0, clear),
        "bel" => (1, 0, b"\x07"),
        "cuu1" => (19, 0, b"\x1b[A"),
        "dl1" => (22, 0, b"\x1b[M"),
        "smcup" => (28, 0, super::ENTER),
        "dim" => (30, 0, b"\x1b[2m"),
        "smso" => (35, 0, b"\x1b[7m"),
        "rmcup" => (40, 0, b"\x1b[?1049l\x1b[23;0;0t"),
        "rmso" => (43, 0, b"\x1b[27m"),
        "il1" => (53, 0, b"\x1b[L"),
        "cud" => (107, 1, b"\x1b[%p1%dB"),
        "cub" => (111, 1, b"\x1b[%p1%dD"),
        "cuf" => (112, 1, b"\x1b[%p1%dC"),
        "cuu" => (114, 1, b"\x1b[%p1%dA"),
        "rc" => (126, 0, b"\x1b8"),
        "sc" => (128, 0, b"\x1b7"),
        "el1" => (269, 0, b"\x1b[1K"),
        "op" => (297, 0, b"\x1b[39;49m"),
        "sitm" => (311, 0, b"\x1b[3m"),
        "bold" => (27, 0, b"\x1b[1m"),
        "sgr0" => (39, 0, super::RESET),
        "smul" => (36, 0, b"\x1b[4m"),
        "rmul" => (44, 0, b"\x1b[24m"),
        "rev" => (34, 0, b"\x1b[7m"),
        "el" => (6, 0, b"\x1b[K"),
        "ed" => (7, 0, b"\x1b[J"),
        "home" => (12, 0, b"\x1b[H"),
        "civis" => (13, 0, b"\x1b[?25l"),
        "cnorm" => (16, 0, b"\x1b[?12l\x1b[?25h"),
        "cup" => (10, 2, b"\x1b[%i%p1%d;%p2%dH"),
        "setaf" => (
            359,
            1,
            b"\x1b[%?%p1%{8}%<%t3%p1%d%e%p1%{16}%<%t9%p1%{8}%-%d%e38;5;%p1%d%;m",
        ),
        "setab" => (
            360,
            1,
            b"\x1b[%?%p1%{8}%<%t4%p1%d%e%p1%{16}%<%t10%p1%{8}%-%d%e48;5;%p1%d%;m",
        ),

        "csr" => (3, 2, b"\x1b[%i%p1%d;%p2%dr"),
        _ => return None,
    };
    Some(cap)
}

pub fn template<'a>(term: &str, code: &str, default: &'a [u8]) -> Option<&'a [u8]> {
    let native = entry(term)?;
    if term == "dumb" || (matches!(code, "setaf" | "setab" | "op") && native.colors == 0) {
        return None;
    }
    Some(match (term, code) {
        ("vt100", "clear") => b"\x1b[H\x1b[J",
        ("vt100" | "ansi", "civis" | "cnorm") => return None,
        ("screen" | "screen-256color", "sgr0") => b"\x1b[m\x0f",
        _ => default,
    })
}
