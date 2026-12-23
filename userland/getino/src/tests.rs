//! What a capture cannot show: inode numbers, which differ on every run, and
//! a kernel that refuses. The expected texts are util-linux 2.42.4's
//! getino's, observed as a black box in the pinned image
//! (tools/bcapture/getino.Dockerfile).
use super::*;

/// Process 8 has inode 1766842, and process 9 cannot be opened.
#[derive(Default)]
struct Fake {
    refuse: Option<i32>,
    /// The kernel has process descriptors, but no pidfs.
    shared: bool,
    /// Each process ends, and another takes its ID, once its descriptor is open.
    ends: bool,
}

impl Kernel for Fake {
    type Process = i32;
    fn open(&mut self, pid: i32) -> io::Result<i32> {
        match (self.refuse, pid) {
            (Some(errno), _) => Err(io::Error::from_raw_os_error(errno)),
            (None, 1 | 8) => Ok(pid),
            _ => Err(io::Error::from_raw_os_error(ESRCH)),
        }
    }
    fn inode(&mut self, process: &i32) -> io::Result<Option<u64>> {
        Ok((!self.shared).then_some(1766834 + *process as u64))
    }
    fn alive(&mut self, _: &i32) -> io::Result<bool> {
        Ok(!self.ends)
    }
    fn namespace(&mut self, _: &i32, pid: i32, kind: &str) -> io::Result<u64> {
        match (pid, kind) {
            (1, "uts") => Err(io::Error::from_raw_os_error(EACCES)),
            (_, "uts") => Ok(4026532555),
            (_, "user") => Ok(4026531837),
            _ => Ok(kind.len() as u64),
        }
    }
}

// errno(3): the same numbers on every host here.
const ESRCH: i32 = 3;
const EACCES: i32 = 13;

fn call(args: &[&str]) -> (u8, String, String) {
    with(&mut Fake::default(), args)
}
fn with(fake: &mut Fake, args: &[&str]) -> (u8, String, String) {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, fake, &mut out, &mut err);
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

#[test]
fn inode_numbers_print_with_or_without_the_pid() {
    assert_eq!(call(&["8"]), (0, "1766842\n".into(), String::new()));
    assert_eq!(call(&["-p", "8", "1"]).1, "8:1766842\n1:1766835\n");
    assert_eq!(call(&["--pidfs", " 8"]).1, "1766842\n");
    assert_eq!(call(&["--print-pid", "--utsns", "8"]).1, "8:4026532555\n");
    assert_eq!(call(&["--userns", "--userns", "08"]).1, "4026531837\n");
    for (option, len) in [("--cgroupns", 6), ("--ipcns", 3), ("--mntns", 3), ("--netns", 3), ("--pidns", 3), ("--timens", 4)] {
        assert_eq!(call(&[option, "8"]).1, format!("{len}\n"), "{option}");
    }
}

#[test]
fn an_inode_number_guards_against_another_process() {
    let gone = "getino: failed to obtain a valid file descriptor for PID 8: No such process\n";
    assert_eq!(call(&["8:1766842"]).1, "1766842\n");
    assert_eq!(call(&["-p", "--utsns", "8:1766842"]).1, "8:4026532555\n");
    assert_eq!(call(&["8:1"]), (1, String::new(), gone.into()));
    assert_eq!(call(&["--utsns", "8:1"]), (1, String::new(), gone.into()));
}

/// The descriptor names the process that was checked. Its ID does so only while
/// that process is there.
#[test]
fn a_namespace_is_that_of_the_process_that_was_checked() {
    let gone = "getino: failed to obtain a valid file descriptor for PID 8: No such process\n";
    let mut kernel = Fake { ends: true, ..Fake::default() };
    for operand in ["8:1766842", "8"] {
        assert_eq!(with(&mut kernel, &["--utsns", operand]), (1, String::new(), gone.into()), "{operand}");
    }
    // The inode number of the descriptor stays right.
    assert_eq!(with(&mut kernel, &["8:1766842"]).1, "1766842\n");
}

/// Before pidfs, every process descriptor had the same inode number.
#[test]
fn a_kernel_without_pidfs_cannot_tell_processes_apart() {
    let mut kernel = Fake { shared: true, ..Fake::default() };
    let refused = "getino: the kernel gives PID 8 no inode number of its own, which needs pidfs (Linux 6.9)\n";
    for args in [&["8"][..], &["--pidfs", "8"], &["8:33"], &["--utsns", "8:33"]] {
        assert_eq!(with(&mut kernel, args), (1, String::new(), refused.into()), "{args:?}");
    }
    assert_eq!(with(&mut kernel, &["--utsns", "8"]).1, "4026532555\n");
}

#[test]
fn the_first_failure_ends_the_run() {
    let missing = "getino: failed to obtain a valid file descriptor for PID 9: No such process\n";
    assert_eq!(call(&["8", "9", "1"]), (1, "1766842\n".into(), missing.into()));
    let refused = "getino: failed to read the uts namespace of PID 1: Permission denied\n";
    assert_eq!(call(&["--utsns", "1"]), (1, String::new(), refused.into()));
    let mut old = Fake { refuse: Some(if cfg!(target_os = "linux") { 38 } else { 78 }), ..Fake::default() };
    assert_eq!(
        with(&mut old, &["8"]).2,
        "getino: failed to obtain a valid file descriptor for PID 8: Function not implemented\n"
    );
}

#[test]
fn help_and_version_need_no_process() {
    let (status, help, _) = call(&["--help"]);
    assert_eq!(status, 0);
    assert!(help.contains("getino [options] PID[:INODE]..."));
    assert_eq!(call(&["-V"]).0, 0);
}

/// The real kernel, on this process alone.
#[cfg(target_os = "linux")]
#[test]
fn the_kernel_answers_for_this_process() {
    let pid = std::process::id().to_string();
    let args = |list: &[&str]| -> Vec<OsString> { list.iter().map(OsString::from).collect() };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(run(&args(&["--utsns", &pid]), &mut System, &mut out, &mut err), 0);
    let link = std::fs::read_link("/proc/self/ns/uts").unwrap();
    assert_eq!(format!("uts:[{}]", String::from_utf8(out).unwrap().trim()), link.to_string_lossy());
    let mut own = Vec::new();
    let status = run(&args(&[&pid]), &mut System, &mut own, &mut err);
    let process = System.open(std::process::id() as i32).unwrap();
    if System.inode(&process).unwrap().is_none() {
        // A kernel with process descriptors but no pidfs.
        assert_eq!((status, own), (1, Vec::new()));
        assert!(String::from_utf8(err).unwrap().ends_with("which needs pidfs (Linux 6.9)\n"));
        return;
    }
    assert_eq!(status, 0);
    let guarded = format!("{pid}:{}", String::from_utf8(own).unwrap().trim());
    assert_eq!(run(&args(&[&guarded]), &mut System, &mut Vec::new(), &mut err), 0);
}
