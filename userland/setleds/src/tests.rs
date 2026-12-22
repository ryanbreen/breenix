//! Each expectation is the reference's answer to the same settings, observed
//! with its requests answered by a stand-in console (suite/README.md).
use super::*;
use std::cell::RefCell;

#[derive(Default)]
struct Fake {
    flags: Option<io::Result<u8>>,
    lights: u8,
    sent: RefCell<Vec<String>>,
}

impl Fake {
    fn new(flags: u8, lights: u8) -> Self {
        Self {
            flags: Some(Ok(flags)),
            lights,
            ..Self::default()
        }
    }
}

impl Keyboard for Fake {
    fn flags(&self) -> io::Result<u8> {
        match &self.flags {
            Some(Ok(f)) => Ok(*f),
            Some(Err(e)) => Err(io::Error::new(e.kind(), e.to_string())),
            None => Err(io::Error::from_raw_os_error(bu_sys::errno::ENOTTY)),
        }
    }
    fn lights(&self) -> io::Result<u8> {
        Ok(self.lights)
    }
    fn set_flags(&self, flags: u8) -> io::Result<()> {
        self.sent.borrow_mut().push(format!("KDSKBLED {flags:#x}"));
        Ok(())
    }
    fn set_lights(&self, lights: Option<u8>) -> io::Result<()> {
        let value = lights.map_or(0xff, u8::from);
        self.sent.borrow_mut().push(format!("KDSETLED {value:#x}"));
        Ok(())
    }
}

fn request(words: &[&str]) -> Request {
    let args: Vec<OsString> = words.iter().map(OsString::from).collect();
    match parse(&args) {
        Parsed::Run(r) => r,
        other => panic!("{words:?} parsed as {other:?}"),
    }
}

fn go(words: &[&str], fake: &Fake) -> (String, Vec<String>) {
    let mut out = Vec::new();
    run(&request(words), fake, &mut out).unwrap();
    (String::from_utf8(out).unwrap(), fake.sent.borrow().clone())
}

#[test]
fn the_bare_report_shows_defaults_flags_and_lights() {
    let (out, sent) = go(&[], &Fake::new(0x25, 0x03));
    assert_eq!(
        out,
        "Current default flags:  NumLock on    CapsLock off   ScrollLock off\n\
         Current flags:          NumLock off   CapsLock on    ScrollLock on \n\
         Current leds:           NumLock on    CapsLock off   ScrollLock on \n"
    );
    assert!(sent.is_empty());
    // -v alone changes nothing and reports the same.
    assert_eq!(go(&["-v"], &Fake::new(0x25, 0x03)).0, out);
}

#[test]
fn each_mode_reports_its_own_line() {
    let (out, sent) = go(&["-D"], &Fake::new(0x12, 0x02));
    assert_eq!(
        out,
        "Current default flags:  NumLock off   CapsLock off   ScrollLock on \n"
    );
    assert!(sent.is_empty());
    let (out, _) = go(&["-F"], &Fake::new(0, 0));
    assert_eq!(
        out,
        "Current flags:          NumLock off   CapsLock off   ScrollLock off\n"
    );
    // -L alone reports the lights and lets them follow the flags again.
    let (out, sent) = go(&["-L"], &Fake::new(0x02, 0x05));
    assert_eq!(
        out,
        "Current leds:           NumLock off   CapsLock on    ScrollLock on \n"
    );
    assert_eq!(sent, ["KDSETLED 0xff"]);
    let (out, sent) = go(&["-L", "-D"], &Fake::new(0, 0));
    assert_eq!(
        out,
        "Current default flags:  NumLock off   CapsLock off   ScrollLock off\n\
         Current leds:           NumLock off   CapsLock off   ScrollLock off\n"
    );
    assert_eq!(sent, ["KDSETLED 0xff"]);
}

#[test]
fn settings_change_the_flags_the_mode_names() {
    assert_eq!(go(&["+num"], &Fake::new(0, 0)).1, ["KDSKBLED 0x2"]);
    assert_eq!(
        go(&["-num", "-caps"], &Fake::new(0x07, 0x07)).1,
        ["KDSKBLED 0x1"]
    );
    assert_eq!(go(&["num"], &Fake::new(0, 0)).1, ["KDSKBLED 0x2"]);
    assert_eq!(
        go(&["caps", "scroll"], &Fake::new(0, 0)).1,
        ["KDSKBLED 0x5"]
    );
    // A setting named twice is applied once, and setting wins over clearing.
    assert_eq!(
        go(&["+num", "-num"], &Fake::new(0x12, 0x02)).1,
        ["KDSKBLED 0x12"]
    );
    assert_eq!(
        go(&["-F", "+scroll"], &Fake::new(0x12, 0x02)).1,
        ["KDSKBLED 0x13"]
    );
    // -D changes the flags and their defaults.
    assert_eq!(
        go(&["-D", "+caps"], &Fake::new(0x12, 0x02)).1,
        ["KDSKBLED 0x56"]
    );
    assert_eq!(
        go(&["--default", "+num"], &Fake::new(0, 0)).1,
        ["KDSKBLED 0x22"]
    );
    // -L changes only the lights; with -D the defaults too; with -F the flags too.
    assert_eq!(
        go(&["-L", "+scroll"], &Fake::new(0x02, 0x05)).1,
        ["KDSETLED 0x5"]
    );
    assert_eq!(
        go(&["-D", "-L", "+num"], &Fake::new(0x12, 0x02)).1,
        ["KDSKBLED 0x32", "KDSETLED 0x2"]
    );
    assert_eq!(
        go(&["-F", "-L", "+num"], &Fake::new(0x12, 0x02)).1,
        ["KDSKBLED 0x12", "KDSETLED 0x2"]
    );
}

#[test]
fn verbose_reports_old_and_new_settings() {
    let (out, _) = go(&["-v", "+caps", "-scroll"], &Fake::new(0x02, 0x02));
    assert_eq!(
        out,
        "Old flags:            NumLock on    CapsLock off   ScrollLock off\n\
         New flags:            NumLock on    CapsLock on    ScrollLock off\n"
    );
    let (out, _) = go(&["-D", "-v", "+caps"], &Fake::new(0x12, 0x02));
    assert_eq!(
        out,
        "Old default flags:    NumLock off   CapsLock off   ScrollLock on \n\
         New default flags:    NumLock off   CapsLock on    ScrollLock on \n\
         Old flags:            NumLock on    CapsLock off   ScrollLock off\n\
         New flags:            NumLock on    CapsLock on    ScrollLock off\n"
    );
    let (out, _) = go(&["-D", "-L", "-v", "+num"], &Fake::new(0, 0));
    assert_eq!(
        out,
        "Old default flags:    NumLock off   CapsLock off   ScrollLock off\n\
         New default flags:    NumLock on    CapsLock off   ScrollLock off\n\
         Old leds:             NumLock off   CapsLock off   ScrollLock off\n\
         New leds:             NumLock on    CapsLock off   ScrollLock off\n"
    );
}

#[test]
fn lights_alone_need_no_flag_request() {
    // Breenix serves the lights but not KDGKBLED yet.
    let pending = || {
        Some(Err(io::Error::new(
            ErrorKind::Unsupported,
            "Breenix does not provide KDGKBLED yet",
        )))
    };
    let fake = Fake {
        flags: pending(),
        lights: 0x01,
        ..Fake::default()
    };
    let (out, sent) = go(&["-L", "-v", "+num"], &fake);
    assert_eq!(sent, ["KDSETLED 0x3"]);
    assert!(out.starts_with("Old leds:             NumLock off   CapsLock off   ScrollLock on \n"));
    for words in [&["+num"][..], &[][..], &["-D", "-L", "+num"][..]] {
        let fake = Fake {
            flags: pending(),
            ..Fake::default()
        };
        let e = run(&request(words), &fake, &mut Vec::new()).unwrap_err();
        assert_eq!(
            e,
            Failure(
                "Unable to read keyboard flags: Breenix does not provide KDGKBLED yet".into(),
                71
            )
        );
        assert!(fake.sent.borrow().is_empty());
    }
}

#[test]
fn a_non_console_is_refused_before_any_change() {
    let fake = Fake::default();
    let e = run(&request(&["-L", "+num"]), &fake, &mut Vec::new()).unwrap_err();
    assert_eq!(
        e,
        Failure(
            "Unable to read keyboard flags: Inappropriate ioctl for device".into(),
            71
        )
    );
}

#[test]
fn arguments_are_whole_words() {
    let parsed = |words: &[&str]| parse(&words.iter().map(OsString::from).collect::<Vec<_>>());
    for bad in ["+Num", "+", "--def", "-vL", "--", "-C"] {
        assert_eq!(parsed(&[bad]), Parsed::Unrecognized(bad.into()), "{bad}");
    }
    assert_eq!(parsed(&["-h", "+num"]), Parsed::Help);
    assert_eq!(parsed(&["+num", "-V"]), Parsed::Version);
    assert_eq!(parsed(&["-V", "-Z"]), Parsed::Version);
    assert_eq!(parsed(&["-Z", "-V"]), Parsed::Unrecognized("-Z".into()));
    let r = request(&["--leds", "--verbose", "--flags", "-scroll"]);
    assert!(r.leds && r.verbose && r.flags && !r.default);
    assert_eq!((r.set, r.clear, r.change), (0, LED_SCROLL, true));
}
