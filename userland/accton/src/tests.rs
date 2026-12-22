//! accton has no suite. The pinned container runs the reference without
//! privilege, so every `on`, `off`, and file case fails with EPERM, which
//! bcapture does not record, and its other output is usage text, which
//! bcapture leaves unrecorded too. These tests cover the calls each form
//! makes, the refusal the reference printed for each, the exit status that
//! carries the error number, and the usage complaints. See acct(2) and
//! acct(5); Breenix serves acct(2) through K55.
use super::*;

#[derive(Default)]
struct Fake {
    calls: Vec<Option<PathBuf>>,
    refuse: Option<i32>,
}

impl Accounting for Fake {
    fn set(&mut self, file: Option<&Path>) -> io::Result<()> {
        self.calls.push(file.map(Path::to_path_buf));
        match self.refuse {
            Some(errno) => Err(io::Error::from_raw_os_error(errno)),
            None => Ok(()),
        }
    }
}

fn call(fake: &mut Fake, args: &[&str]) -> (u8, String, String) {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, fake, &mut out, &mut err);
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

#[test]
fn on_off_and_a_file_reach_acct() {
    let mut fake = Fake::default();
    assert_eq!(
        call(&mut fake, &["ON"]).1,
        "Turning on process accounting, file set to the default '/var/log/account/pacct'.\n"
    );
    assert_eq!(call(&mut fake, &["Off"]).1, "Turning off process accounting.\n");
    assert_eq!(
        call(&mut fake, &["--", "log/pacct"]).1,
        "Turning on process accounting, file set to 'log/pacct'.\n"
    );
    assert_eq!(
        fake.calls,
        [Some(PathBuf::from(DEFAULT_FILE)), None, Some(PathBuf::from("log/pacct"))]
    );
}

#[test]
fn the_exit_status_is_the_error_number() {
    // Observed in the pinned image: EPERM 1, ENOENT 2, and EISDIR 21.
    for (errno, text) in [(1, "Operation not permitted"), (2, "No such file or directory")] {
        let mut fake = Fake {
            refuse: Some(errno),
            ..Fake::default()
        };
        let (status, out, err) = call(&mut fake, &["pacct"]);
        assert_eq!(status, errno as u8);
        assert_eq!(out, "Turning on process accounting, file set to 'pacct'.\n");
        assert_eq!(err, format!("accton: {text}\n"));
    }
}

/// An unprivileged caller announces the change and then reports the
/// refusal, as the reference did in the pinned image for each of these
/// (bcapture does not record a refused call, so the suite cannot).
#[test]
fn an_unprivileged_caller_is_refused_after_the_announcement() {
    let on = "Turning on process accounting, file set to the default '/var/log/account/pacct'.\n";
    let off = "Turning off process accounting.\n";
    for (args, announced) in [
        (&["on"][..], on),
        (&["off"][..], off),
        (&["OFF"][..], off),
        (&["--", "off"][..], off),
        (&["acct.log"][..], "Turning on process accounting, file set to 'acct.log'.\n"),
    ] {
        let mut fake = Fake {
            refuse: Some(1),
            ..Fake::default()
        };
        assert_eq!(
            call(&mut fake, args),
            (1, announced.to_string(), "accton: Operation not permitted\n".into()),
            "{args:?}"
        );
    }
}

#[test]
fn usage_complaints_go_to_standard_output() {
    let tail = "Usage: accton [OPTION] on|off|ACCOUNTING_FILE\nTry 'accton --help' for more information.\n";
    let mut fake = Fake::default();
    assert_eq!(call(&mut fake, &[]), (1, format!("accton: no arguments\n{tail}"), String::new()));
    assert_eq!(call(&mut fake, &["--"]).1, format!("accton: no arguments\n{tail}"));
    assert_eq!(call(&mut fake, &["on", "off"]).1, format!("accton: too many arguments\n{tail}"));
    assert_eq!(
        call(&mut fake, &["-x"]),
        (1, tail.to_string(), "accton: invalid option -- 'x'\n".into())
    );
    assert!(fake.calls.is_empty());
}
