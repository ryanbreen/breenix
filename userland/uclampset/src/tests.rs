//! Showing and changing clamps over a stand-in kernel that has them, with the
//! lines the reference gave on such a Linux kernel.
use super::*;
use std::collections::BTreeMap;

const ENOENT: i32 = 2;
const ESRCH: i32 = 3;
const EINVAL: i32 = 22;

/// Process 7 has the threads 7 and 8; this process is 50, with 50 and 51.
struct Fake {
    tasks: BTreeMap<u32, SchedAttr>,
    files: Option<(u32, u32)>,
}

impl Fake {
    fn new() -> Self {
        let mut attr = SchedAttr::default();
        attr.util_max = 1024;
        Fake { tasks: [0, 7, 8, 50, 51].map(|task| (task, attr)).into(), files: Some((1024, 1024)) }
    }
}

impl Clamps for Fake {
    fn get(&mut self, pid: u32) -> io::Result<SchedAttr> {
        self.tasks.get(&pid).copied().ok_or(io::Error::from_raw_os_error(ESRCH))
    }
    fn set(&mut self, pid: u32, attr: &SchedAttr) -> io::Result<()> {
        let task = self.tasks.get_mut(&pid).unwrap();
        let mut next = *attr;
        if attr.util_min == u32::MAX {
            next.util_min = 0;
        }
        if attr.util_max == u32::MAX {
            next.util_max = 1024;
        }
        if next.util_min > next.util_max || next.util_max > 1024 {
            return Err(io::Error::from_raw_os_error(EINVAL));
        }
        *task = next;
        Ok(())
    }
    fn tasks(&mut self, pid: u32) -> io::Result<Vec<u32>> {
        match pid {
            7 | 50 => Ok(vec![pid, pid + 1]),
            _ => Err(io::Error::from_raw_os_error(ENOENT)),
        }
    }
    fn name(&mut self, _: u32) -> io::Result<Vec<u8>> {
        Ok(b"sleep\n".to_vec())
    }
    fn read(&mut self, path: &str) -> io::Result<String> {
        let (min, max) = self.files.ok_or(io::Error::from_raw_os_error(ENOENT))?;
        Ok(format!("{}\n", if path == SYSTEM_MIN { min } else { max }))
    }
    fn write(&mut self, path: &str, value: u32) -> io::Result<()> {
        if value > 1024 {
            return Err(io::Error::from_raw_os_error(EINVAL));
        }
        let (min, max) = self.files.as_mut().unwrap();
        *(if path == SYSTEM_MIN { min } else { max }) = value;
        Ok(())
    }
}

fn go(kernel: &mut Fake, line: &str) -> (String, String, String) {
    let args: Vec<OsString> = line.split(' ').map(Into::into).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let end = format!("{:?}", run(&args, 50, kernel, &mut out, &mut err));
    (end, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

#[test]
fn a_change_keeps_the_clamp_not_given() {
    let mut k = Fake::new();
    assert_eq!(go(&mut k, "-p 7").1, "sleep (7) util_clamp: min: 0 max: 1024\n");
    assert_eq!(go(&mut k, "-m 200 -M 700 -p 7"), ("Exit(0)".into(), String::new(), String::new()));
    assert_eq!(go(&mut k, "-v -M 600 -p 7").1, "sleep (7) util_clamp: min: 200 max: 600\n");
    assert_eq!(k.tasks[&7].flags & !UTIL_CLAMP_MIN, UTIL_CLAMP_MAX);
    assert_eq!(go(&mut k, "-m 700 -p 7").2, "uclampset: failed to set pid 7's uclamp values: Invalid argument\n");
    assert_eq!(go(&mut k, "-v -m -1 -R -p 7").1, "sleep (7) util_clamp: min: 0 max: 600\n");
    assert_eq!(k.tasks[&7].flags & RESET_ON_FORK, RESET_ON_FORK);
    // Without a value, -R changes nothing.
    assert_eq!(go(&mut k, "-R -p 8").1, "sleep (8) util_clamp: min: 0 max: 1024\n");
    assert_eq!(k.tasks[&8].flags, 0);
    assert_eq!(go(&mut k, "-p 0").1, "sleep (50) util_clamp: min: 0 max: 1024\n");
}

#[test]
fn all_tasks_covers_each_thread() {
    let mut k = Fake::new();
    assert_eq!(
        go(&mut k, "-a -v -m 10 -M 20 -p 7").1,
        "sleep (7) util_clamp: min: 10 max: 20\nsleep (8) util_clamp: min: 10 max: 20\n"
    );
    assert_eq!(go(&mut k, "-a -m 30 -p 7").2, "uclampset: failed to set tid 7's uclamp values: Invalid argument\n");
}

#[test]
fn all_tasks_of_pid_0_are_its_own() {
    // The reference looks for the threads of a process 0, and finds none.
    let mut k = Fake::new();
    assert_eq!(
        go(&mut k, "-a -v -m 10 -p 0"),
        (
            "Exit(0)".into(),
            "sleep (50) util_clamp: min: 10 max: 1024\nsleep (51) util_clamp: min: 10 max: 1024\n".into(),
            String::new()
        )
    );
}

#[test]
fn a_command_runs_with_the_clamps_set() {
    let mut k = Fake::new();
    assert_eq!(go(&mut k, "-m 100 echo -m x"), (r#"Run(["echo", "-m", "x"])"#.into(), String::new(), String::new()));
    assert_eq!(k.tasks[&0].util_min, 100);
    assert_eq!(go(&mut k, "-m 300 -M 200 echo").0, "Exit(1)");
}

#[test]
fn system_limits_are_read_checked_and_written() {
    let mut k = Fake::new();
    assert_eq!(go(&mut k, "-s").1, "System util_clamp: min: 1024 max: 1024\n");
    assert_eq!(go(&mut k, "-s -m 100"), ("Exit(0)".into(), String::new(), String::new()));
    assert_eq!(go(&mut k, "-s -v -M 700").1, "System util_clamp: min: 100 max: 700\n");
    for line in ["-s -m 800", "-s -M 50", "-s -m -1"] {
        assert_eq!(go(&mut k, line).2, "uclampset: util_min must be <= util_max: Invalid argument\n");
    }
    assert_eq!(go(&mut k, "-s -M -1").2, format!("uclampset: cannot write {SYSTEM_MAX}: Invalid argument\n"));
    assert_eq!(k.files, Some((100, 700)));
}

#[test]
fn nothing_to_change_shows_the_usage() {
    let mut k = Fake::new();
    for line in ["-v", "-R echo hi", "-p -1", "--help"] {
        let (end, out, _) = go(&mut k, line);
        assert_eq!((end.as_str(), out.as_str()), ("Exit(0)", HELP), "{line}");
    }
    assert_eq!(go(&mut k, "-V").1, concat!("uclampset (Wonderland) ", env!("CARGO_PKG_VERSION"), "\n"));
}
