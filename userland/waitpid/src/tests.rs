use super::*;
use std::collections::BTreeMap;

/// Processes by PID, each exiting at a step of the fake clock (None: never).
struct Fake {
    exits: BTreeMap<i32, Option<u32>>,
    step: u32,
    timeouts: Vec<Option<Duration>>,
}

impl Fake {
    fn new(exits: &[(i32, Option<u32>)]) -> Self {
        Self {
            exits: exits.iter().copied().collect(),
            step: 0,
            timeouts: Vec::new(),
        }
    }
}

impl Watcher for Fake {
    type Watch = i32;
    fn open(&mut self, pid: i32) -> io::Result<i32> {
        match self.exits.get(&pid) {
            Some(Some(0)) | None => Err(io::Error::from_raw_os_error(bu_sys::errno::ESRCH)),
            Some(_) => Ok(pid),
        }
    }
    /// Like bu-sys: without a timeout, return only once something exits.
    fn wait(&mut self, watches: &[&i32], timeout: Option<Duration>) -> io::Result<Vec<usize>> {
        self.timeouts.push(timeout);
        loop {
            self.step += 1;
            let done: Vec<usize> = watches
                .iter()
                .enumerate()
                .filter(|(_, pid)| self.exits[pid].is_some_and(|at| at <= self.step))
                .map(|(i, _)| i)
                .collect();
            if !done.is_empty() || timeout.is_some() {
                return Ok(done);
            }
            assert!(self.step < 100, "waiting forever");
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
fn waits_for_every_process_and_says_so_when_verbose() {
    let mut fake = Fake::new(&[(10, Some(2)), (11, Some(1))]);
    let (status, out, err) = call(&mut fake, &["-v", "10", "11"]);
    assert_eq!((status, err.as_str()), (0, ""));
    assert_eq!(out, "PID 11 finished\nPID 10 finished\n");
    assert_eq!(fake.timeouts, [None, None]);
}

#[test]
fn a_count_stops_early() {
    let mut fake = Fake::new(&[(10, Some(1)), (11, None)]);
    assert_eq!(call(&mut fake, &["--count=1", "-v", "10", "11"]), (0, "PID 10 finished\n".into(), String::new()));
}

#[test]
fn a_timeout_exits_3() {
    let mut fake = Fake::new(&[(10, None)]);
    let (status, out, _) = call(&mut fake, &["-v", "-t", "0.25", "10"]);
    assert_eq!((status, out.as_str()), (TIMEOUT, "Timeout expired\n"));
    assert!(fake.timeouts[0].is_some_and(|t| t <= Duration::from_millis(250)));
}

#[test]
fn a_zero_timeout_has_no_limit() {
    let mut fake = Fake::new(&[(10, Some(3))]);
    assert_eq!(call(&mut fake, &["-t", "0", "10"]).0, 0);
    assert_eq!(fake.timeouts, [None]);
}

#[test]
fn exited_processes_are_errors_unless_skipped() {
    let mut fake = Fake::new(&[(10, Some(0)), (11, Some(1))]);
    assert_eq!(
        call(&mut fake, &["10", "11"]),
        (1, String::new(), "waitpid: could not open pid 10: No such process\n".into())
    );
    assert_eq!(
        call(&mut fake, &["-ev", "10", "11"]),
        (0, "PID 11 finished\n".into(), "waitpid: PID 10 has exited, skipping\n".into())
    );
    assert_eq!(call(&mut fake, &["-e", "10"]), (0, String::new(), String::new()));
}

#[test]
fn argument_errors_match_the_reference() {
    let cases: [(&[&str], &str); 11] = [
        (&[], "waitpid: no PIDs specified\n"),
        (&["abc"], "waitpid: failed to parse pid: 'abc'\n"),
        (&["0"], "waitpid: failed to parse pid: '0': Numerical result out of range\n"),
        (&["2147483648"], "waitpid: failed to parse pid: '2147483648': Numerical result out of range\n"),
        (&["-t", "abc", "10"], "waitpid: Could not parse timeout: 'abc'\n"),
        (&["-t", "", "10"], "waitpid: Could not parse timeout: ''\n"),
        (&["-t", "-1", "10"], "waitpid: could not set timer: Invalid argument\n"),
        (&["-c", "0", "10"], "waitpid: Invalid count: '0': Numerical result out of range\n"),
        (&["-c", "3", "10", "11"], "waitpid: can't wait for 3 of 2 PIDs\n"),
        (&["-c", "1", "-e", "10"], "waitpid: mutually exclusive arguments: --count --exited\n"),
        (&["-1"], "waitpid: invalid option -- '1'\nTry 'waitpid --help' for more information.\n"),
    ];
    for (args, expected) in cases {
        let mut fake = Fake::new(&[(10, None), (11, None)]);
        assert_eq!(call(&mut fake, args), (1, String::new(), expected.to_string()), "{args:?}");
    }
}

#[test]
fn timeouts_read_like_strtod() {
    assert_eq!(seconds(OsStr::new(" 1e-1")), Some(0.1));
    assert_eq!(seconds(OsStr::new("+2")), Some(2.0));
    assert_eq!(seconds(OsStr::new("0.1x")), None);
    assert_eq!(seconds(OsStr::new("nan")), None);
}
