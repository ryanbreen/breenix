use super::*;

/// Descriptors 0 and 1 are pipes; 2 is not; a file named "fifo" opens.
struct Fake {
    sizes: Vec<(RawFd, usize)>,
    sets: Vec<(RawFd, usize)>,
}

impl Fake {
    fn new() -> Self {
        Self {
            sizes: vec![(0, 65536), (1, 65536)],
            sets: Vec::new(),
        }
    }
}

fn badf() -> io::Error {
    io::Error::from_raw_os_error(9)
}

impl Pipes for Fake {
    fn open(&mut self, path: &OsStr) -> io::Result<File> {
        if path == "fifo" {
            // Any open file stands in; its descriptor becomes a pipe.
            let file = File::open("/")?;
            self.sizes.push((file.as_raw_fd(), 8192));
            Ok(file)
        } else {
            Err(io::ErrorKind::NotFound.into())
        }
    }
    fn size(&mut self, fd: RawFd) -> io::Result<usize> {
        self.sizes.iter().find(|(f, _)| *f == fd).map(|(_, n)| *n).ok_or_else(badf)
    }
    fn set(&mut self, fd: RawFd, bytes: usize) -> io::Result<usize> {
        self.size(fd)?;
        self.sets.push((fd, bytes));
        Ok(bytes.next_power_of_two().max(4096))
    }
    fn unread(&mut self, fd: RawFd) -> io::Result<usize> {
        if fd == 0 {
            Ok(12)
        } else {
            Err(badf())
        }
    }
    fn max_size(&mut self) -> io::Result<usize> {
        Ok(1 << 20)
    }
}

fn call(fake: &mut Fake, args: &[&str]) -> (End, String, String) {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let end = run(&args, fake, &mut out, &mut err);
    (end, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

#[test]
fn get_reports_targets_in_order_and_counts_failed_fionread_as_zero() {
    let (end, out, err) = call(&mut Fake::new(), &["-gv", "-o", "-i"]);
    assert_eq!(end, End::Exit(0));
    assert_eq!(out, "pipe\tsize\tunread\nfd 1\t65536\t0\nfd 0\t65536\t12\n");
    assert_eq!(err, "");
}

#[test]
fn set_defaults_to_stdout_and_the_maximum_then_runs_the_command() {
    let mut fake = Fake::new();
    let (end, _, err) = call(&mut fake, &["-v", "--", "echo", "ran"]);
    assert_eq!(end, End::Run(vec!["echo".into(), "ran".into()]));
    assert_eq!(fake.sets, [(1, 1 << 20)]);
    assert_eq!(err, "pipesz: fd 1 pipe buffer size set to 1048576\n");
}

#[test]
fn failures_warn_unless_quiet_and_stop_only_with_check() {
    let (end, _, err) = call(&mut Fake::new(), &["-s", "5000", "-e", "-o", "--", "true"]);
    assert_eq!(end, End::Run(vec!["true".into()]));
    assert_eq!(err, "pipesz: cannot set pipe buffer size of fd 2: Bad file descriptor\n");

    let (end, _, err) = call(&mut Fake::new(), &["-q", "-s", "5000", "-e", "-f", "nope"]);
    assert_eq!(end, End::Exit(0));
    assert_eq!(err, "");

    let mut fake = Fake::new();
    let (end, _, err) = call(&mut fake, &["-cq", "-s", "5000", "-e", "-o", "--", "true"]);
    assert_eq!(end, End::Exit(1));
    assert_eq!(err, "pipesz: cannot set pipe buffer size of fd 2: Bad file descriptor\n");
    assert!(fake.sets.is_empty(), "stdout came after the failure");
}

#[test]
fn files_open_by_path_and_name_their_rows() {
    let (end, out, err) = call(&mut Fake::new(), &["-g", "-f", "fifo", "-f", "missing"]);
    assert_eq!(end, End::Exit(0));
    assert_eq!(out, "fifo\t8192\t0\n");
    assert_eq!(err, "pipesz: cannot open missing: No such file or directory\n");
}

#[test]
fn argument_errors() {
    let cases: [(&[&str], &str); 6] = [
        (&["-g", "-s", "1"], "pipesz: mutually exclusive arguments: --get --set\n"),
        (&["-g", "--", "true"], "pipesz: cannot specify a command with --get\n"),
        (&["-s", "abc"], "pipesz: invalid size argument: 'abc': Invalid argument\n"),
        (&["-s", "-5"], "pipesz: invalid size argument: '-5': Invalid argument\n"),
        (&["-n", "abc", "-g"], "pipesz: invalid fd argument: 'abc'\n"),
        (
            &["-n", "99999999999", "-g"],
            "pipesz: invalid fd argument: '99999999999': Numerical result out of range\n",
        ),
    ];
    for (args, want) in cases {
        let (end, out, err) = call(&mut Fake::new(), args);
        assert_eq!((end, out.as_str(), err.as_str()), (End::Exit(1), "", want), "{args:?}");
    }
}

#[test]
fn the_last_size_wins_with_a_warning() {
    let mut fake = Fake::new();
    let (end, _, err) = call(&mut fake, &["-s", "1K", "-s", "0x2000"]);
    assert_eq!(end, End::Exit(0));
    assert_eq!(err, "pipesz: using last specified size\n");
    assert_eq!(fake.sets, [(1, 8192)]);

    let (_, _, err) = call(&mut Fake::new(), &["-q", "-s", "1K", "-s", "2K"]);
    assert_eq!(err, "");
}

#[test]
fn options_end_at_the_command() {
    let (end, _, _) = call(&mut Fake::new(), &["extra", "-g"]);
    assert_eq!(end, End::Run(vec!["extra".into(), "-g".into()]));
}
