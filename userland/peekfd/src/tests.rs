//! What a capture cannot show: reads, threads, signals, new programs, and a
//! kernel that refuses. The reference shows no reads on aarch64, and never
//! ends by itself. The texts are psmisc 23.7's peekfd's, observed as a black
//! box in the pinned image (tools/bcapture/linux.Dockerfile).
use super::*;
use std::collections::VecDeque;

const READ: u64 = trace::READ_WRITE[0];
const WRITE: u64 = trace::READ_WRITE[1];
// errno(3): the same numbers on every host here.
const EPERM: i32 = 1;
const EINTR: i32 = 4;
const EIO: i32 = 5;

/// A script of stops. A call's buffer address is an index in `memory`.
#[derive(Default)]
struct Fake {
    refuse: Vec<(&'static str, i32)>,
    first: Option<Stop>,
    stops: VecDeque<(i32, Stop, Registers)>,
    now: Registers,
    memory: Vec<Vec<u8>>,
    log: Vec<String>,
}

impl Fake {
    fn step(&mut self, name: &'static str, what: String) -> io::Result<()> {
        self.log.push(format!("{name} {what}"));
        match self.refuse.iter().find(|(refused, _)| *refused == name) {
            Some((_, errno)) => Err(io::Error::from_raw_os_error(*errno)),
            None => Ok(()),
        }
    }

    /// A whole call by a thread: its two stops.
    fn call(mut self, thread: i32, number: u64, fd: u64, bytes: &[u8], result: i64) -> Self {
        let entry = Registers { number, args: [fd, self.memory.len() as u64, 4096], result: 0 };
        self.memory.push(bytes.to_vec());
        self.stops.push_back((thread, Stop::SystemCall, entry));
        // aarch64 has the result in place of the first argument.
        let exit = Registers { args: [result as u64, entry.args[1], 4096], result, ..entry };
        self.stops.push_back((thread, Stop::SystemCall, exit));
        self
    }

    fn write(self, fd: u64, text: &str) -> Self {
        self.call(5, WRITE, fd, text.as_bytes(), text.len() as i64)
    }

    fn stop(mut self, thread: i32, stop: Stop) -> Self {
        self.stops.push_back((thread, stop, Registers::default()));
        self
    }
}

impl Kernel for Fake {
    fn threads(&mut self, pid: i32) -> io::Result<Vec<i32>> {
        self.step("threads", pid.to_string())?;
        Ok(vec![pid, 6])
    }
    fn attach(&mut self, thread: i32) -> io::Result<()> {
        self.step("attach", thread.to_string())
    }
    fn detach(&mut self, thread: i32, signal: i32) -> io::Result<()> {
        self.step("detach", format!("{thread} {signal}"))
    }
    fn set_options(&mut self, thread: i32, follow: bool) -> io::Result<()> {
        self.step("options", format!("{thread} {follow}"))
    }
    fn resume(&mut self, thread: i32, signal: i32) -> io::Result<()> {
        self.step("resume", format!("{thread} {signal}"))
    }
    fn wait(&mut self, thread: Option<i32>) -> io::Result<(i32, Stop)> {
        if let Some(thread) = thread {
            return Ok((thread, self.first.unwrap_or(Stop::Signal(trace::STOP))));
        }
        let (id, stop, registers) = self.stops.pop_front().ok_or(io::ErrorKind::NotFound)?;
        if id == 0 {
            return Err(io::Error::from_raw_os_error(EINTR));
        }
        self.now = registers;
        Ok((id, stop))
    }
    fn registers(&mut self, _: i32) -> io::Result<Registers> {
        Ok(self.now)
    }
    fn read_memory(&mut self, _: i32, address: u64, len: usize) -> Vec<u8> {
        let bytes = &self.memory[address as usize];
        bytes[..len.min(bytes.len())].to_vec()
    }
}

fn run_on(kernel: &mut Fake, line: &str) -> (u8, String, String) {
    let args: Vec<OsString> = line.split_whitespace().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, kernel, &mut out, &mut err);
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

fn output(mut kernel: Fake, line: &str) -> String {
    let (status, out, err) = run_on(&mut kernel, line);
    assert_eq!((status, &*err), (0, ""), "{line}");
    out
}

#[test]
fn every_byte_is_shown_as_the_reference_shows_it() {
    let bytes: Vec<u8> = (0..=255).collect();
    let kernel = || Fake::default().call(5, WRITE, 3, &bytes, 256);
    let code = |range: std::ops::RangeInclusive<u8>| range.map(|b| format!(" [{b:02x}] ")).collect::<String>();
    let ascii: String = (' '..='~').collect();
    let expected = [&code(1..=9), "\n", &code(11..=12), "\n", &code(14..=31), &ascii, "\x08", &code(128..=255)].concat();
    assert_eq!(output(kernel(), "-n 5"), expected);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(run(&["-8n".into(), "5".into()], &mut kernel(), &mut out, &mut err), 0);
    assert_eq!(out, bytes);
}

#[test]
fn a_header_comes_where_the_descriptor_or_the_direction_changes() {
    let kernel = || {
        Fake::default().write(3, "a").write(3, "b\n").write(4, "c\n").call(5, READ, 4, b"d\nrest", 2).write(4, "")
    };
    assert_eq!(output(kernel(), "5"), "\nwriting fd 3:\nab\n\nwriting fd 4:\nc\n\nreading fd 4:\nd\n");
    assert_eq!(output(kernel(), "-n 5"), "ab\nc\nd\n");
    assert_eq!(output(kernel(), "5 4 9"), "\nwriting fd 4:\nc\n\nreading fd 4:\nd\n");
}

#[test]
fn an_echo_is_left_out_with_d() {
    let kernel = || Fake::default().call(5, READ, 0, b"ls\n", 3).write(1, "ls\n").write(1, "x").write(2, "ls\n");
    assert_eq!(output(kernel(), "-d 5"), "\nreading fd 0:\nls\n\nwriting fd 1:\nx\nwriting fd 2:\nls\n");
    assert_eq!(output(kernel(), "-n 5"), "ls\nls\nxls\n");
}

#[test]
fn failed_and_other_calls_show_nothing() {
    let other = Fake::default().call(5, WRITE, 3, b"bad", -9).call(5, 999, 3, b"other", 5);
    assert_eq!(output(other, "5"), "");
}

#[test]
fn threads_have_their_own_calls_and_headers() {
    let mut kernel = Fake::default().call(5, WRITE, 3, b"a", 1).call(6, WRITE, 3, b"b", 1);
    // The second thread's call starts inside the first one's.
    kernel.stops.swap(1, 2);
    let expected = "\nwriting fd 3 (thread 5):\na\nwriting fd 3 (thread 6):\nb";
    assert_eq!(run_on(&mut kernel, "-t 5"), (0, expected.into(), String::new()));
    assert_eq!(kernel.log[..5], ["threads 5", "attach 5", "options 5 false", "attach 6", "options 6 false"]);
}

#[test]
fn a_new_child_is_shown_after_its_first_stop() {
    let mut kernel = Fake::default().stop(7, Stop::Signal(trace::STOP)).call(7, WRITE, 1, b"child", 5).stop(7, Stop::Gone);
    assert_eq!(run_on(&mut kernel, "-c 5").1, "\nwriting fd 1:\nchild");
    assert_eq!(kernel.log, ["attach 5", "options 5 true", "resume 5 0", "resume 7 0", "resume 7 0", "resume 7 0"]);
}

#[test]
fn signals_reach_the_process() {
    let mut kernel = Fake::default()
        .stop(5, Stop::Signal(10))
        .stop(0, Stop::Gone)
        .stop(5, Stop::Signal(SIGTRAP))
        .stop(5, Stop::Signal(trace::STOP))
        .stop(5, Stop::Signal(trace::STOP));
    kernel.first = Some(Stop::Signal(15));
    assert_eq!(run_on(&mut kernel, "5").0, 0);
    // The first SIGSTOP is the one that tracing sent, and the second is not.
    assert_eq!(kernel.log[2..], ["resume 5 15", "resume 5 10", "resume 5 5", "resume 5 0", "resume 5 19"]);
}

#[test]
fn a_new_program_is_inside_its_call() {
    let kernel = Fake::default().stop(5, Stop::Program).stop(5, Stop::SystemCall).write(1, "new");
    assert_eq!(output(kernel, "-n 5"), "new");
}

#[test]
fn a_kernel_without_options_reports_calls_as_traps() {
    let mut kernel = Fake { refuse: vec![("options", EIO)], ..Fake::default() }.write(1, "text");
    for stop in &mut kernel.stops {
        stop.1 = Stop::Signal(SIGTRAP);
    }
    assert_eq!(output(kernel, "-n 5"), "text");
    let mut kernel = Fake { refuse: vec![("options", EIO)], ..Fake::default() };
    let expected = "peekfd: cannot follow the children of 5: Input/output error\n";
    assert_eq!(run_on(&mut kernel, "-c 5"), (1, String::new(), expected.into()));
    assert_eq!(kernel.log.last().unwrap(), "detach 5 0");
}

#[test]
fn a_refused_process_is_named() {
    for (call, line) in [("attach", "5"), ("attach", "-t 5"), ("threads", "-t 5")] {
        let mut kernel = Fake { refuse: vec![(call, EPERM)], ..Fake::default() };
        assert_eq!(run_on(&mut kernel, line), (1, String::new(), "Error attaching to pid 5\n".into()), "{line}");
    }
}

#[test]
fn bad_arguments_start_nothing() {
    for (line, message) in [
        ("", "missing process ID\nTry 'peekfd --help' for more information."),
        ("-x 5", "invalid option -- 'x'\nTry 'peekfd --help' for more information."),
        ("1x", "invalid process ID: '1x'"),
        ("5 y", "invalid file descriptor: 'y'"),
    ] {
        let mut kernel = Fake::default();
        assert_eq!(run_on(&mut kernel, line), (1, String::new(), format!("peekfd: {message}\n")), "{line}");
        assert!(kernel.log.is_empty());
    }
    assert_eq!(run_on(&mut Fake::default(), "-h"), (0, HELP.into(), String::new()));
}

/// The real calls, on a real process: a shell that waits for a line before it
/// writes, runs another program, and ends.
#[cfg(target_os = "linux")]
#[test]
fn a_real_process_is_shown_until_it_ends() {
    struct Live(std::process::Child);
    impl Kernel for Live {
        fn threads(&mut self, pid: i32) -> io::Result<Vec<i32>> {
            System.threads(pid)
        }
        fn attach(&mut self, thread: i32) -> io::Result<()> {
            System.attach(thread)
        }
        fn detach(&mut self, thread: i32, signal: i32) -> io::Result<()> {
            System.detach(thread, signal)
        }
        fn set_options(&mut self, thread: i32, follow: bool) -> io::Result<()> {
            System.set_options(thread, follow)
        }
        fn resume(&mut self, thread: i32, signal: i32) -> io::Result<()> {
            // It is traced now, so let it go on.
            if let Some(mut input) = self.0.stdin.take() {
                input.write_all(b"go\n")?;
            }
            System.resume(thread, signal)
        }
        fn wait(&mut self, thread: Option<i32>) -> io::Result<(i32, Stop)> {
            System.wait(thread)
        }
        fn registers(&mut self, thread: i32) -> io::Result<Registers> {
            System.registers(thread)
        }
        fn read_memory(&mut self, thread: i32, address: u64, len: usize) -> Vec<u8> {
            System.read_memory(thread, address, len)
        }
    }
    use std::process::Stdio;
    let script = "read line; echo first; (echo child; exit 0); exec sh -c 'echo \"$0\" >&2' last";
    let child = std::process::Command::new("sh")
        .args(["-c", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id().to_string();
    let args: Vec<OsString> = ["-t", "-n", "-c", &pid, "1", "2"].map(OsString::from).into();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(run(&args, &mut Live(child), &mut out, &mut err), 0);
    assert_eq!(String::from_utf8(out).unwrap(), "first\nchild\nlast\n");
    assert!(err.is_empty());
}
