//! What a capture cannot show: the filter for both architectures, the calls
//! that install it, their order, a kernel that refuses, and the help and
//! version output. The expected bytes and texts are util-linux 2.41.5's
//! enosys's, observed as a black box in the pinned image
//! (tools/bcapture/linux.Dockerfile) on aarch64, and in the same Debian
//! release on x86_64.
use super::*;

#[derive(Default)]
struct Fake {
    refuse: Option<(&'static str, i32)>,
    log: Vec<String>,
}

impl Fake {
    fn step(&mut self, name: &'static str) -> io::Result<()> {
        self.log.push(name.into());
        match self.refuse {
            Some((refused, errno)) if refused == name => Err(io::Error::from_raw_os_error(errno)),
            _ => Ok(()),
        }
    }
}

const ENVIRONMENT: u64 = 0xffff_f5bf_81f0;

impl Kernel for Fake {
    fn write_file(&mut self, path: &OsStr, bytes: &[u8]) -> io::Result<()> {
        self.log.push(format!("{} {}", path.to_string_lossy(), bytes.len()));
        self.step("write")
    }
    fn seccomp_mode(&mut self) -> io::Result<i32> {
        self.step("mode").map(|()| 0)
    }
    fn set_no_new_privs(&mut self) -> io::Result<()> {
        self.step("no-new-privs")
    }
    fn install(&mut self, filter: &[Instruction]) -> io::Result<()> {
        self.log.push(format!("{} steps", filter.len()));
        self.step("install")
    }
    fn environment(&self) -> u64 {
        ENVIRONMENT
    }
    fn exec(&mut self, words: &[&OsStr]) -> io::Error {
        self.log.push(words.join(OsStr::new(" ")).to_string_lossy().into_owned());
        io::ErrorKind::NotFound.into()
    }
}

// errno(3): the same number on every host here.
const EINVAL: i32 = 22;

fn call_on(machine: Machine, fake: &mut Fake, args: &[&str]) -> (u8, Vec<u8>, String) {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run_on(machine, &args, fake, &mut out, &mut err);
    (status, out, String::from_utf8(err).unwrap())
}

/// The dumped filter, eight bytes in hexadecimal to a line, without the four
/// opening steps and the closing one.
fn dump(machine: Machine, args: &[&str]) -> Vec<String> {
    let args: Vec<&str> = ["-d"].iter().chain(args).copied().collect();
    let (status, out, _) = call_on(machine, &mut Fake::default(), &args);
    assert_eq!((status, out.len() % 8), (0, 0));
    let lines: Vec<String> =
        out.chunks(8).map(|c| c.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join("")).collect();
    assert_eq!(lines[0], "2000000004000000");
    assert_eq!(lines[2..4], ["0600000000000300", "2000000000000000"]);
    assert_eq!(lines.last().unwrap(), "060000000000ff7f");
    lines[4..lines.len() - 1].to_vec()
}

#[test]
#[cfg(target_endian = "little")]
fn the_filter_fits_each_architecture() {
    assert_eq!(dump(AARCH64, &["-s", "uname:EPERM", "-s", "getuid"]), [
        "15000001ae000000", "0600000026000500", "15000001a0000000", "0600000001000500",
    ]);
    assert_eq!(dump(X86_64, &["-s", "uname"]), ["150000013f000000", "0600000026000500"]);
    let architecture = |machine| {
        let bytes = call_on(machine, &mut Fake::default(), &["-d"]).1;
        (bytes.len(), bytes[8..16].to_vec())
    };
    assert_eq!(architecture(AARCH64), (40, vec![0x15, 0, 1, 0, 0xb7, 0, 0, 0xc0]));
    assert_eq!(architecture(X86_64), (40, vec![0x15, 0, 1, 0, 0x3e, 0, 0, 0xc0]));
}

#[test]
#[cfg(target_endian = "little")]
fn ioctls_compare_the_whole_request() {
    assert_eq!(dump(AARCH64, &["-i", "FIOCLEX", "-i", "99999999999:2", "-s", "uname"]), [
        "15000001a0000000", "0600000026000500", "150001001d000000", "060000000000ff7f",
        "2000000018000000", "15000003ffe77648", "200000001c000000", "1500000117000000", "0600000002000500",
        "2000000018000000", "1500000351540000", "200000001c000000", "1500000100000000", "0600000019000500",
    ]);
}

/// The program must still start when execve itself is to fail.
#[test]
#[cfg(target_endian = "little")]
fn a_blocked_execve_spares_the_first_program() {
    assert_eq!(dump(AARCH64, &["-s", "execve"]), [
        "15000005dd000000", "2000000020000000", "15000003f081bff5", "2000000024000000", "15000001ffff0000",
        "060000000000ff7f", "2000000000000000", "15000001dd000000", "0600000026000500",
    ]);
}

#[test]
fn the_filter_goes_in_before_the_program_starts() {
    let mut fake = Fake::default();
    let (status, out, err) = call_on(AARCH64, &mut fake, &["-s", "uname", "prog", "-x"]);
    assert_eq!((status, out, err.as_str()), (2, Vec::new(), "enosys: Could not exec: No such file or directory\n"));
    assert_eq!(fake.log, ["mode", "no-new-privs", "7 steps", "install", "prog -x"]);
}

#[test]
fn a_kernel_without_filters_never_runs_the_program() {
    for (step, errno, message) in [
        ("mode", EINVAL, "Seccomp non-functional: Invalid argument"),
        ("no-new-privs", EINVAL, "Could not run prctl(PR_SET_NO_NEW_PRIVS): Invalid argument"),
        ("install", EINVAL, "Could not seccomp filter: Invalid argument"),
    ] {
        let mut fake = Fake { refuse: Some((step, errno)), ..Fake::default() };
        let (status, _, err) = call_on(AARCH64, &mut fake, &["-s", "uname", "prog"]);
        assert_eq!((status, err), (2, format!("enosys: {message}\n")));
        assert_eq!(fake.log.last().unwrap(), step);
    }
}

#[test]
fn a_dump_to_a_file_still_runs_the_program() {
    let mut fake = Fake::default();
    assert_eq!(call_on(AARCH64, &mut fake, &["--dump=f", "-s", "uname", "prog"]).0, 2);
    assert_eq!(fake.log[0], "f 56");
    assert_eq!(fake.log.last().unwrap(), "prog");
    let mut fake = Fake::default();
    assert_eq!(call_on(AARCH64, &mut fake, &["-d=f"]).0, 0);
    assert_eq!(fake.log, ["f 40", "write"]);
    let mut fake = Fake::default();
    assert_eq!(call_on(AARCH64, &mut fake, &["-d", "prog"]).0, 0);
    assert!(fake.log.is_empty());
}

/// The reference lets a larger number spill into the filter's action, so
/// `uname:-1` kills the program. Here it is no error number.
#[test]
fn error_numbers_stay_in_range() {
    for code in ["-1", "4096", "99999", "eperm", ""] {
        let (status, _, err) = call_on(AARCH64, &mut Fake::default(), &["-s", &format!("uname:{code}"), "prog"]);
        assert_eq!((status, err), (1, format!("enosys: Unknown errno: '{code}'\n")));
    }
    assert_eq!(block(OsStr::new("160:4095"), std::iter::empty(), ENOSYS), Ok(Block { number: 160, error: 4095 }));
}

#[test]
fn lists_help_and_version_run_nothing() {
    let (status, out, _) = call_on(X86_64, &mut Fake::default(), &["--list", "prog"]);
    let text = String::from_utf8(out).unwrap();
    assert_eq!((status, text.lines().count()), (0, 375));
    assert!(text.starts_with("  156 _sysctl\n   43 accept\n"), "{text:.60}");
    assert_eq!(call_on(AARCH64, &mut Fake::default(), &["--list"]).1.split(|&b| b == b'\n').count(), 319);
    assert!(String::from_utf8(call_on(HOST, &mut Fake::default(), &["-h"]).1).unwrap().contains("--list-ioctl"));
    assert_eq!(call_on(HOST, &mut Fake::default(), &["-V"]).0, 0);
}
