//! The expected fields and reports are the reference's for the same
//! arguments, observed with its requests answered by a stand-in console
//! (suite/README.md).
use super::*;
use std::cell::RefCell;

struct Fake {
    answer: io::Result<(i32, i32)>,
    refuse_set: bool,
    sent: RefCell<Vec<(i32, i32)>>,
}

impl Fake {
    fn new(delay: i32, period: i32) -> Self {
        Self {
            answer: Ok((delay, period)),
            refuse_set: false,
            sent: RefCell::new(Vec::new()),
        }
    }
}

impl Repeat for Fake {
    fn repeat(&self, delay: i32, period: i32) -> io::Result<(i32, i32)> {
        self.sent.borrow_mut().push((delay, period));
        let asked = delay < 0 && period < 0;
        let stored = match &self.answer {
            Err(e) => return Err(io::Error::from_raw_os_error(e.raw_os_error().unwrap())),
            Ok(_) if self.refuse_set && !asked => return Err(io::Error::from_raw_os_error(1)),
            Ok(_) => self
                .sent
                .borrow()
                .iter()
                .rev()
                .find(|(d, p)| *d >= 0 && *p >= 0)
                .copied(),
        };
        Ok(stored.unwrap_or_else(|| *self.answer.as_ref().unwrap()))
    }
}

fn settings(words: &[&str]) -> Settings {
    let args: Vec<OsString> = words.iter().map(OsString::from).collect();
    match parse(&args) {
        Parsed::Run(s) => s,
        _ => panic!("{words:?} did not parse"),
    }
}

#[test]
fn rates_read_as_strtod_reads_them() {
    let cases: &[(&str, i32)] = &[
        ("20", 50),
        ("2.0", 500),
        ("30", 33),
        ("31", 32),
        ("50", 20),
        ("1.5", 666),
        ("10.9", 91),
        ("7", 142),
        ("3.3", 303),
        ("100", 10),
        ("499", 2),
        ("501", 1),
        ("2000", 1),
        ("1000.5", 1),
        ("0.001", 1_000_000),
        ("0.0001", 10_000_000),
        ("1e2", 10),
        ("0x10", 62),
        (" 20", 50),
        ("12abc", 83),
        ("0", 1),
        ("-5", 1),
        ("abc", 1),
        ("", 1),
        ("inf", 1),
        ("nan", 1),
    ];
    for &(word, period) in cases {
        assert_eq!(
            request(250, rate_value(word.as_bytes())).1,
            period,
            "-r {word:?}"
        );
    }
}

#[test]
fn delays_read_as_atoi_reads_them() {
    let cases: &[(&str, i32)] = &[
        ("600", 600),
        ("100", 100),
        ("2000", 2000),
        ("300.7", 300),
        (" 400", 400),
        ("0x10", 1),
        ("1e3", 1),
        ("abc", 1),
        ("0", 1),
        ("-1", 1),
        ("99999999999", 1_215_752_191),
    ];
    for &(word, delay) in cases {
        assert_eq!(
            request(delay_value(word.as_bytes()), 10.9).0,
            delay,
            "-d {word:?}"
        );
    }
}

#[test]
fn options_and_defaults() {
    assert_eq!(
        settings(&[]),
        Settings {
            rate: 10.9,
            delay: 250,
            print: false,
            silent: false
        }
    );
    let s = settings(&["--rate=20", "--delay", "500", "extra"]);
    assert_eq!((s.rate, s.delay), (20.0, 500));
    let s = settings(&["-r20", "-d500", "--ra=30", "-ps"]);
    assert_eq!(
        (s.rate, s.delay, s.print, s.silent),
        (30.0, 500, true, true)
    );
    let args = |w: &[&str]| w.iter().map(OsString::from).collect::<Vec<_>>();
    assert!(matches!(parse(&args(&["-V", "--bogus"])), Parsed::Version));
    assert!(
        matches!(parse(&args(&["--bogus", "-V"])), Parsed::Usage(m) if m == "unrecognized option '--bogus'")
    );
    assert!(
        matches!(parse(&args(&["-r"])), Parsed::Usage(m) if m == "option requires an argument -- 'r'")
    );
    assert!(matches!(parse(&args(&["-Z"])), Parsed::Usage(m) if m == "invalid option -- 'Z'"));
}

fn go(words: &[&str], fake: &Fake) -> (String, End, Vec<(i32, i32)>) {
    let mut out = Vec::new();
    let end = run(&settings(words), fake, &mut out).unwrap();
    (
        String::from_utf8(out).unwrap(),
        end,
        fake.sent.borrow().clone(),
    )
}

#[test]
fn setting_reports_the_old_and_the_new_repeat() {
    let (out, end, sent) = go(&["-r", "20", "-d", "500"], &Fake::new(250, 33));
    assert_eq!(
        out,
        "old delay 250, period 33\nTypematic Rate set to 20.0 cps (delay = 500 ms)\n"
    );
    assert_eq!(end, End::Done);
    assert_eq!(sent, [(-1, -1), (500, 50), (-1, -1)]);
    // -s keeps the old setting's line.
    let (out, _, sent) = go(&["-s"], &Fake::new(250, 33));
    assert_eq!(out, "old delay 250, period 33\n");
    assert_eq!(sent[1], (250, 91));
}

#[test]
fn print_reports_without_changing() {
    let (out, end, sent) = go(&["-p", "-r", "20"], &Fake::new(250, 33));
    assert_eq!(
        out,
        "Typematic Rate is 30.3 cps\nCurrent keyboard delay 250 ms\nCurrent keyboard period 33 ms\n"
    );
    assert_eq!((end, sent), (End::Done, vec![(-1, -1)]));
    assert_eq!(
        go(&["-p"], &Fake::new(500, 0)).0.lines().next(),
        Some("Typematic Rate is 0.0 cps")
    );
    assert_eq!(
        go(&["-p"], &Fake::new(500, 7)).0.lines().next(),
        Some("Typematic Rate is 142.9 cps")
    );
}

#[test]
fn refusals() {
    let none = || Fake {
        answer: Err(io::Error::from_raw_os_error(bu_sys::errno::ENOTTY)),
        refuse_set: false,
        sent: RefCell::new(Vec::new()),
    };
    assert_eq!(go(&["-p"], &none()).0, "Not supported\n");
    assert_eq!(go(&["-p"], &none()).1, End::NotSupported);
    assert_eq!(go(&["-r", "20"], &none()).1, End::Controller);
    let mut fake = Fake::new(250, 33);
    fake.refuse_set = true;
    let (out, end, _) = go(&["-r", "20"], &fake);
    assert_eq!(out, "old delay 250, period 33\n");
    assert_eq!(
        end,
        End::Failed("ioctl KDKBDREP: Operation not permitted".into())
    );
}
