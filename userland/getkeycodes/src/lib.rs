//! getkeycodes(8): print the console's table from scancodes to keycodes, read
//! an entry at a time with KDGETKEYCODE (ioctl_console(2)). Scancodes 0x80 to
//! 0xff stand for those the keyboard sends after e0. The layout is the one
//! kbd's getkeycodes prints (suite/README.md).
#![forbid(unsafe_code)]
use bu_keyboard::front::{Front, HELP, VERSION};
use bu_opt::Spec;
use bu_sys::console;
use std::{ffi::OsString, fmt::Write as _, io::Write as _, process::ExitCode};

const FRONT: Front = Front {
    name: "getkeycodes",
    version: env!("CARGO_PKG_VERSION"),
    help: "Usage: getkeycodes
Print the console's table from scancodes to keycodes: the plain scancodes,
and those that follow e0. A scancode with no keycode shows -.

  -h, --help     show this help
  -V, --version  show the version",
};
const OPTIONS: &[Spec] = &[HELP, VERSION];

/// The last scancode whose keycode the kernel fixes at the same number.
const FIXED: u32 = 88;
/// Where the scancodes after e0 start in the table.
const ESCAPED: u32 = 128;
const ROW: u32 = 8;

/// The table, with each scancode's keycode from `keycode`, or None where the
/// console refuses it.
fn table(keycode: impl Fn(u32) -> Option<u32>) -> String {
    let mut out = String::from("Plain scancodes xx (hex) versus keycodes (dec)\n");
    // A refused entry in the fixed range counts as its own number.
    let moved = (1..=FIXED).find(|&scan| keycode(scan).is_some_and(|code| code != scan));
    match moved {
        Some(1) => {}
        Some(first) => {
            let same = first - 1;
            let _ = writeln!(
                out,
                "for 1-{same} (0x01-0x{same:02x}) scancode equals keycode"
            );
        }
        None => {
            let _ = writeln!(
                out,
                "0 is an error; for 1-{FIXED} (0x01-0x{FIXED:02x}) scancode equals keycode"
            );
        }
    }
    let first = moved.unwrap_or(FIXED);
    for scan in first / ROW * ROW..2 * ESCAPED {
        if scan == ESCAPED {
            out.push_str("\n\nEscaped scancodes e0 xx (hex)\n");
        }
        if scan % ROW == 0 {
            let prefix = if scan < ESCAPED { " 0x" } else { "e0 " };
            let _ = write!(out, "\n{prefix}{:02x}: ", scan % ESCAPED);
        }
        // Below the first difference the scancode is the keycode.
        let code = if scan < first || (moved.is_none() && scan == first) {
            Some(scan)
        } else {
            keycode(scan)
        };
        let _ = match code {
            Some(code) => write!(out, " {code:3}"),
            None => write!(out, "   -"),
        };
    }
    out.push('\n');
    out
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<OsString> = argv.skip(1).collect();
    // Operands are ignored, as the reference ignores them.
    let run = || {
        FRONT.options(OPTIONS, &args)?;
        let console = FRONT.console(None)?;
        let text = table(|scan| console::keycode(&console.0, scan).ok());
        Ok(FRONT.printed(bu_diag::stdout(|out| out.write_all(text.as_bytes()))))
    };
    run().unwrap_or_else(|status| status)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The console whose table the reference was shown: a scancode under
    /// `equal` is its own keycode, a later one is one more (starting again
    /// after 255), and those from `known` on are refused.
    fn shown(equal: u32, known: u32) -> Vec<String> {
        let text = table(|scan| {
            let code = if scan < equal { scan } else { scan % 255 + 1 };
            (scan < known).then_some(code)
        });
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn a_table_that_differs_from_the_fifth_scancode() {
        let lines = shown(5, 256);
        assert_eq!(
            lines[..5],
            [
                "Plain scancodes xx (hex) versus keycodes (dec)",
                "for 1-4 (0x01-0x04) scancode equals keycode",
                "",
                " 0x00:    0   1   2   3   4   6   7   8",
                " 0x08:    9  10  11  12  13  14  15  16",
            ]
        );
        assert_eq!(
            lines[18..23],
            [
                " 0x78:  121 122 123 124 125 126 127 128",
                "",
                "Escaped scancodes e0 xx (hex)",
                "",
                "e0 00:  129 130 131 132 133 134 135 136",
            ]
        );
        assert_eq!(
            lines.last().unwrap(),
            "e0 78:  249 250 251 252 253 254 255   1"
        );
        assert_eq!(lines.len(), 38);
    }

    #[test]
    fn rows_that_only_repeat_the_scancode_are_left_out() {
        let lines = shown(88, 256);
        assert_eq!(lines[1], "for 1-87 (0x01-0x57) scancode equals keycode");
        assert_eq!(lines[3], " 0x58:   89  90  91  92  93  94  95  96");
        let lines = shown(1, 256);
        assert_eq!(lines[1..3], ["", " 0x00:    0   2   3   4   5   6   7   8"]);
        let lines = shown(2, 256);
        assert_eq!(lines[1], "for 1-1 (0x01-0x01) scancode equals keycode");
    }

    #[test]
    fn refused_scancodes_show_a_dash() {
        let lines = shown(5, 100);
        assert_eq!(lines[15], " 0x60:   97  98  99 100   -   -   -   -");
        // A console that refuses them all still has the fixed range.
        let lines = shown(256, 0);
        assert_eq!(
            lines[1..4],
            [
                "0 is an error; for 1-88 (0x01-0x58) scancode equals keycode",
                "",
                " 0x58:   88   -   -   -   -   -   -   -",
            ]
        );
    }
}
