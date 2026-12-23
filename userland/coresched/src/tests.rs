//! Success and failure paths over a stand-in kernel, with the messages the
//! reference gave on a Linux kernel that has core scheduling.
use super::*;
use std::collections::HashMap;

const EPERM: i32 = 1;
const ESRCH: i32 = 3;

/// PID 50 is this process and 1 is another user's; others exist when listed.
struct Fake {
    cookies: HashMap<u32, u64>,
    calls: Vec<String>,
}

impl Fake {
    fn new() -> Self {
        Fake { cookies: [(50, 0), (7, 0xabc), (9, 0)].into(), calls: Vec::new() }
    }
    fn check(&self, pid: u32) -> io::Result<()> {
        match pid {
            1 => Err(io::Error::from_raw_os_error(EPERM)),
            _ if self.cookies.contains_key(&pid) => Ok(()),
            _ => Err(io::Error::from_raw_os_error(ESRCH)),
        }
    }
}

impl Cookies for Fake {
    fn get(&mut self, pid: u32) -> io::Result<u64> {
        self.check(pid)?;
        Ok(self.cookies[&pid])
    }
    fn create(&mut self, pid: u32, scope: Scope) -> io::Result<()> {
        self.check(pid)?;
        self.calls.push(format!("create {pid} {scope:?}"));
        self.cookies.insert(pid, 0xf00d);
        Ok(())
    }
    fn pull(&mut self, pid: u32) -> io::Result<()> {
        self.check(pid)?;
        self.calls.push(format!("pull {pid}"));
        self.cookies.insert(50, self.cookies[&pid]);
        Ok(())
    }
    fn push(&mut self, pid: u32, scope: Scope) -> io::Result<()> {
        self.check(pid)?;
        self.calls.push(format!("push {pid} {scope:?}"));
        self.cookies.insert(pid, self.cookies[&50]);
        Ok(())
    }
}

/// The end, standard output, standard error, and the calls that changed a cookie.
fn go(line: &str) -> (String, String, String, String) {
    let args: Vec<OsString> = line.split(' ').filter(|w| !w.is_empty()).map(Into::into).collect();
    let (mut kernel, mut out, mut err) = (Fake::new(), Vec::new(), Vec::new());
    let end = format!("{:?}", run(&args, 50, &mut kernel, &mut out, &mut err));
    (end, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap(), kernel.calls.join(", "))
}

#[test]
fn get_shows_a_cookie() {
    assert_eq!(go(""), ("Exit(0)".into(), "cookie of pid 50 is 0x0\n".into(), String::new(), String::new()));
    assert_eq!(go("get -s 7").1, "cookie of pid 7 is 0xabc\n");
    assert_eq!(go("-s 99").2, "coresched: Failed to get cookie from PID 99: No such process\n");
    assert_eq!(go("-s 1").2, "coresched: Failed to get cookie from PID 1: Operation not permitted\n");
}

#[test]
fn new_creates_a_cookie_for_a_task_or_a_command() {
    let (end, out, err, calls) = go("new -d 7");
    assert_eq!((end.as_str(), out.as_str(), err.as_str(), calls.as_str()), ("Exit(0)", "", "", "create 7 ThreadGroup"));
    assert_eq!(go("new -v -t pid -d 7").2, "coresched: set cookie of PID 7 to 0xf00d\n");
    assert_eq!(go("new -t pgid -d 7").3, "create 7 ProcessGroup");
    assert_eq!(go("new -d 99").2, "coresched: Failed to create cookie for PID 99: No such process\n");
    let (end, _, err, calls) = go("new -v -- echo -n hi");
    assert_eq!(end, r#"Run(["echo", "-n", "hi"])"#);
    assert_eq!((err.as_str(), calls.as_str()), ("coresched: set cookie of PID 50 to 0xf00d\n", "create 50 ThreadGroup"));
}

#[test]
fn copy_takes_the_source_cookie_and_gives_it_on() {
    let (end, _, err, calls) = go("copy -v -s 7 -t pgid -d 9");
    assert_eq!((end.as_str(), calls.as_str()), ("Exit(0)", "pull 7, push 9 ProcessGroup"));
    assert_eq!(err, "coresched: copied cookie 0xabc from PID 7 to PID 9\n");
    let (end, _, err, calls) = go("copy -v -s 7 echo");
    assert_eq!((end.as_str(), calls.as_str()), (r#"Run(["echo"])"#, "pull 7"));
    assert_eq!(err, "coresched: set cookie of PID 7 to 0xabc\n");
    assert_eq!(go("copy -v -d 9").2, "coresched: copied cookie 0x0 from PID 50 to PID 9\n");
    // The command is not run without its cookie.
    let (end, _, err, _) = go("copy -s 99 echo");
    assert_eq!((end.as_str(), err.as_str()), ("Exit(1)", "coresched: Failed to pull cookie from PID 99: No such process\n"));
    assert_eq!(go("copy -s 7 -d 99").2, "coresched: Failed to push cookie to PID 99: No such process\n");
}

#[test]
fn help_and_version_need_no_kernel() {
    assert!(go("--help").1.starts_with("Usage: coresched"));
    assert_eq!(go("get -V").1, concat!("coresched (Wonderland) ", env!("CARGO_PKG_VERSION"), "\n"));
}
