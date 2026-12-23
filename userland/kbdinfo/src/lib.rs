//! kbdinfo(1): read a virtual console's display mode, keyboard mode, Meta key
//! handling, and lock flags (KDGETMODE, KDGKBMODE, KDGKBMETA, and KDGKBLED of
//! ioctl_console(2)), or test one of them. What kbd's kbdinfo prints for each
//! is recorded in suite/README.md.
#![forbid(unsafe_code)]
use bu_keyboard::{
    front::{last, Front, CONSOLE, HELP, VERSION},
    K_MEDIUMRAW, K_RAW, K_UNICODE, K_XLATE,
};
use bu_opt::Spec;
use bu_sys::console::{self, LED_CAPS, LED_NUM, LED_SCROLL};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Write},
    process::ExitCode,
};

const FRONT: Front = Front {
    name: "kbdinfo",
    version: env!("CARGO_PKG_VERSION"),
    help: "Usage: kbdinfo [-C DEVICE] getmode [text|graphics]
       kbdinfo [-C DEVICE] gkbmode [raw|xlate|mediumraw|unicode]
       kbdinfo [-C DEVICE] gkbmeta [metabit|escprefix]
       kbdinfo [-C DEVICE] gkbled [scrolllock|numlock|capslock]
Print the console's display mode, its keyboard mode, how it sends the Meta
key, or its lock flags. With a value, print nothing, and exit 0 when the
console has that value and 1 when it does not.

  -C, --console=DEVICE  use this console
  -h, --help            show this help
  -V, --version         show the version",
};
const OPTIONS: &[Spec] = &[CONSOLE, HELP, VERSION];

// ioctl_console(2)'s values.
const KD_TEXT: i32 = 0;
const KD_GRAPHICS: i32 = 1;
const K_METABIT: i32 = 3;
const K_ESCPREFIX: i32 = 4;

/// What kbdinfo reads from a console.
trait Settings {
    fn display_mode(&self) -> io::Result<i32>;
    fn keyboard_mode(&self) -> io::Result<i32>;
    fn meta_mode(&self) -> io::Result<i32>;
    fn lock_flags(&self) -> io::Result<u8>;
}

impl Settings for File {
    fn display_mode(&self) -> io::Result<i32> {
        console::display_mode(self)
    }
    fn keyboard_mode(&self) -> io::Result<i32> {
        console::keyboard_mode(self).map(i32::from)
    }
    fn meta_mode(&self) -> io::Result<i32> {
        console::meta_mode(self)
    }
    fn lock_flags(&self) -> io::Result<u8> {
        console::lock_flags(self)
    }
}

/// What to print, if anything, and whether the answer is a success.
type Answer = (Option<String>, bool);

fn ask(from: &impl Settings, what: &OsStr, value: Option<&OsStr>) -> Result<Answer, String> {
    let is = |name: &str| value.is_some_and(|value| value.eq_ignore_ascii_case(name));
    let named = |setting: io::Result<i32>, names: &[(i32, &str)], what: &str| {
        let setting =
            setting.map_err(|e| format!("Unable to read {what}: {}", bu_diag::file_error(&e)))?;
        let name = names.iter().find(|(n, _)| *n == setting).map(|(_, s)| *s);
        Ok(match (name, value) {
            (Some(name), Some(_)) => (None, is(name)),
            (Some(name), None) => (Some(name.to_owned()), true),
            (None, _) => (None, false),
        })
    };
    match what.to_str() {
        Some("getmode") => named(
            from.display_mode(),
            &[(KD_TEXT, "text"), (KD_GRAPHICS, "graphics")],
            "console mode",
        ),
        Some("gkbmode") => named(
            from.keyboard_mode(),
            &[
                (K_RAW.into(), "raw"),
                (K_XLATE.into(), "xlate"),
                (K_MEDIUMRAW.into(), "mediumraw"),
                (K_UNICODE.into(), "unicode"),
            ],
            "keyboard mode",
        ),
        Some("gkbmeta") => named(
            from.meta_mode(),
            &[(K_METABIT, "metabit"), (K_ESCPREFIX, "escprefix")],
            "meta key handling mode",
        ),
        Some("gkbled") => {
            let flags = from.lock_flags().map_err(|e| {
                format!("Unable to read keyboard flags: {}", bu_diag::file_error(&e))
            })?;
            let locks = [
                (LED_SCROLL, "scrolllock"),
                (LED_NUM, "numlock"),
                (LED_CAPS, "capslock"),
            ];
            if value.is_some() {
                let on = locks
                    .iter()
                    .any(|&(bit, name)| is(name) && flags & bit != 0);
                return Ok((None, on));
            }
            let state = |bit| if flags & bit != 0 { "on" } else { "off" };
            let list = locks.map(|(bit, name)| format!("{name}:{}", state(bit)));
            Ok((Some(list.join(" ")), true))
        }
        _ => Err(format!("Unrecognized argument: {}", what.to_string_lossy())),
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<OsString> = argv.skip(1).collect();
    run(&args).unwrap_or_else(|status| status)
}

fn run(args: &[OsString]) -> Result<ExitCode, ExitCode> {
    let parsed = FRONT.options(OPTIONS, args)?;
    let Some(what) = parsed.operands.first() else {
        return Err(FRONT.error("Not enough arguments.", 1));
    };
    let console = FRONT.console(last(&parsed, "console"))?;
    let value = parsed.operands.get(1).copied();
    let (text, success) = ask(&console.0, what, value).map_err(|e| FRONT.error(e, 1))?;
    if let Some(text) = text {
        return Ok(FRONT.printed(bu_diag::stdout(|out| writeln!(out, "{text}"))));
    }
    Ok(if success {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A console that answers from its fields; None refuses the request.
    #[derive(Default)]
    struct Fake {
        display: Option<i32>,
        keyboard: Option<i32>,
        meta: Option<i32>,
        flags: Option<u8>,
    }

    fn answer<T: Copy>(value: Option<T>) -> io::Result<T> {
        value.ok_or_else(|| io::ErrorKind::InvalidInput.into())
    }

    impl Settings for Fake {
        fn display_mode(&self) -> io::Result<i32> {
            answer(self.display)
        }
        fn keyboard_mode(&self) -> io::Result<i32> {
            answer(self.keyboard)
        }
        fn meta_mode(&self) -> io::Result<i32> {
            answer(self.meta)
        }
        fn lock_flags(&self) -> io::Result<u8> {
            answer(self.flags)
        }
    }

    fn asked(from: &Fake, what: &str, value: Option<&str>) -> Result<Answer, String> {
        ask(from, OsStr::new(what), value.map(OsStr::new))
    }

    fn says(text: &str) -> Result<Answer, String> {
        Ok((Some(text.to_owned()), true))
    }

    #[test]
    fn each_mode_has_the_name_the_reference_prints() {
        for (mode, name) in ["text", "graphics"].iter().enumerate() {
            let console = Fake {
                display: Some(mode as i32),
                ..Fake::default()
            };
            assert_eq!(asked(&console, "getmode", None), says(name));
        }
        for (mode, name) in ["raw", "xlate", "mediumraw", "unicode"].iter().enumerate() {
            let console = Fake {
                keyboard: Some(mode as i32),
                ..Fake::default()
            };
            assert_eq!(asked(&console, "gkbmode", None), says(name));
        }
        for (mode, name) in [(3, "metabit"), (4, "escprefix")] {
            let console = Fake {
                meta: Some(mode),
                ..Fake::default()
            };
            assert_eq!(asked(&console, "gkbmeta", None), says(name));
        }
        let console = Fake {
            display: Some(2),
            keyboard: Some(4),
            meta: Some(5),
            flags: None,
        };
        for what in ["getmode", "gkbmode", "gkbmeta"] {
            assert_eq!(asked(&console, what, None), Ok((None, false)), "{what}");
        }
    }

    #[test]
    fn lock_flags_print_together_and_test_apart() {
        // The default flags in bits 4 to 6 do not count.
        let console = Fake {
            flags: Some(0x12),
            ..Fake::default()
        };
        assert_eq!(
            asked(&console, "gkbled", None),
            says("scrolllock:off numlock:on capslock:off")
        );
        for (name, on) in [
            ("scrolllock", false),
            ("NumLock", true),
            ("capslock", false),
            ("zz", false),
        ] {
            assert_eq!(
                asked(&console, "gkbled", Some(name)),
                Ok((None, on)),
                "{name}"
            );
        }
    }

    #[test]
    fn a_value_is_tested_without_case_and_printed_nowhere() {
        let console = Fake {
            display: Some(0),
            keyboard: Some(3),
            ..Fake::default()
        };
        assert_eq!(asked(&console, "getmode", Some("TEXT")), Ok((None, true)));
        assert_eq!(
            asked(&console, "getmode", Some("graphics")),
            Ok((None, false))
        );
        assert_eq!(asked(&console, "gkbmode", Some("zz")), Ok((None, false)));
    }

    #[test]
    fn refusals_and_unknown_words() {
        let console = Fake::default();
        for (what, named) in [
            ("getmode", "console mode"),
            ("gkbmode", "keyboard mode"),
            ("gkbmeta", "meta key handling mode"),
            ("gkbled", "keyboard flags"),
        ] {
            let message = asked(&console, what, None).unwrap_err();
            assert_eq!(message, format!("Unable to read {named}: Invalid argument"));
        }
        assert_eq!(
            asked(&console, "zz", None).unwrap_err(),
            "Unrecognized argument: zz"
        );
    }
}
