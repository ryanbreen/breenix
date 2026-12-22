use super::*;

/// A process table of one process, PID 7, with a score and an adjustment.
struct Fake {
    score: io::Result<i64>,
    adjustment: i64,
    writes: Vec<(i32, i32)>,
    refuse: Option<i32>,
}

impl Fake {
    fn new() -> Self {
        Self {
            score: Ok(666),
            adjustment: 0,
            writes: Vec::new(),
            refuse: None,
        }
    }
}

impl Oom for Fake {
    fn score(&mut self, pid: i32) -> io::Result<i64> {
        if pid != 7 {
            return Err(io::ErrorKind::NotFound.into());
        }
        self.score.as_ref().map(|n| *n).map_err(|e| e.kind().into())
    }
    fn adjustment(&mut self, pid: i32) -> io::Result<i64> {
        if pid == 7 || pid == std::process::id() as i32 {
            Ok(self.adjustment)
        } else {
            Err(io::ErrorKind::NotFound.into())
        }
    }
    fn adjust(&mut self, pid: i32, value: i32) -> io::Result<()> {
        if let Some(errno) = self.refuse {
            return Err(io::Error::from_raw_os_error(errno));
        }
        self.writes.push((pid, value));
        self.adjustment = value.into();
        Ok(())
    }
}

fn call(fake: &mut Fake, args: &[&str]) -> (End, String, String) {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let end = run(&args, fake, &mut out, &mut err);
    (end, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

#[test]
fn showing_a_process_prints_both_values() {
    let (end, out, _) = call(&mut Fake::new(), &["-p", "7"]);
    assert_eq!(end, End::Exit(0));
    assert_eq!(
        out,
        "pid 7's current OOM score: 666\npid 7's current OOM score adjust value: 0\n"
    );
}

#[test]
fn a_kernel_without_the_score_file_cannot_show_a_process() {
    // Breenix has oom_score_adj (K44) but no oom_score.
    let mut fake = Fake::new();
    fake.score = Err(io::ErrorKind::NotFound.into());
    let (end, out, err) = call(&mut fake, &["-p", "7"]);
    assert_eq!(end, End::Exit(1));
    assert_eq!(out, "");
    assert_eq!(err, "choom: failed to read OOM score value: No such file or directory\n");
}

#[test]
fn setting_reports_the_old_and_new_values() {
    let mut fake = Fake::new();
    fake.adjustment = -3;
    let (end, out, _) = call(&mut fake, &["--pid", "7", "--adjust", "3", "-n", "+4"]);
    assert_eq!(end, End::Exit(0));
    assert_eq!(out, "pid 7's OOM score adjust value changed from -3 to 4\n");
    assert_eq!(fake.writes, [(7, 4)]);
}

#[test]
fn a_refused_value_is_reported() {
    let mut fake = Fake::new();
    fake.refuse = Some(22);
    let (end, _, err) = call(&mut fake, &["-n", "2000", "-p", "7"]);
    assert_eq!(end, End::Exit(1));
    assert!(err.starts_with("choom: failed to set score adjust value: "), "{err}");
}

#[test]
fn a_command_runs_after_the_caller_is_adjusted() {
    let mut fake = Fake::new();
    let (end, out, _) = call(&mut fake, &["-n", "300", "--", "cat", "-n"]);
    assert_eq!(end, End::Run(vec!["cat".into(), "-n".into()]));
    assert_eq!(out, "");
    assert_eq!(fake.writes, [(std::process::id() as i32, 300)]);
}

#[test]
fn argument_errors_match_the_reference() {
    let cases: [(&[&str], &str); 8] = [
        (&[], "choom: no PID or COMMAND specified\nTry 'choom --help' for more information.\n"),
        (&["-p", "0"], "choom: no PID or COMMAND specified\nTry 'choom --help' for more information.\n"),
        (&["ls"], "choom: no OOM score adjust value specified\nTry 'choom --help' for more information.\n"),
        (&["-p", "7", "-n", "3", "extra"], "choom: invalid argument: extra\nTry 'choom --help' for more information.\n"),
        (&["-p", "1x"], "choom: invalid PID argument: '1x'\n"),
        (&["-p", "99999999999"], "choom: invalid PID argument: '99999999999': Numerical result out of range\n"),
        (&["-n", "0x10", "-p", "7"], "choom: invalid adjust argument: '0x10'\n"),
        (&["-x", "-V"], "choom: invalid option -- 'x'\nTry 'choom --help' for more information.\n"),
    ];
    for (args, expected) in cases {
        let (end, out, err) = call(&mut Fake::new(), args);
        assert_eq!((end, out.as_str(), err.as_str()), (End::Exit(1), "", expected), "{args:?}");
    }
}

#[test]
fn information_options_answer_before_a_later_error() {
    let (end, out, err) = call(&mut Fake::new(), &["-V", "-x"]);
    assert_eq!(end, End::Exit(0));
    assert!(out.starts_with("choom (Wonderland) "), "{out}");
    assert_eq!(err, "");
}

#[test]
fn a_missing_program_exits_127() {
    let error = io::Error::from(io::ErrorKind::NotFound);
    let (message, status) = exec_error(OsStr::new("/nonexistent"), &error);
    assert_eq!(message, "failed to execute /nonexistent: No such file or directory");
    assert_eq!(status, 127);
}
