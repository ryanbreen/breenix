//! What a capture cannot show: the persona each request asks the kernel for
//! (a capture sees only what the program reads back, on one kernel), the
//! names other than setarch, a kernel that refuses, and the help and version
//! output. The expected texts are util-linux 2.41.5's setarch's, observed as
//! a black box in the pinned image (tools/bcapture/linux.Dockerfile).
use super::*;

#[derive(Default)]
struct Fake {
    current: u32,
    refuse: Option<i32>,
    set: Vec<u32>,
    ran: Vec<Vec<OsString>>,
    missing: bool,
}

impl Kernel for Fake {
    fn personality(&mut self, persona: u32) -> io::Result<u32> {
        if persona == QUERY {
            return Ok(self.current);
        }
        if let Some(errno) = self.refuse {
            return Err(io::Error::from_raw_os_error(errno));
        }
        self.set.push(persona);
        Ok(std::mem::replace(&mut self.current, persona))
    }
    fn exec(&mut self, program: &OsStr, args: &[&OsStr]) -> io::Error {
        let mut words = vec![program.to_owned()];
        words.extend(args.iter().map(|a| a.to_os_string()));
        self.ran.push(words);
        if self.missing {
            io::ErrorKind::NotFound.into()
        } else {
            io::Error::from_raw_os_error(EACCES)
        }
    }
}

// errno(3): EACCES and EINVAL have the same numbers on every host here.
const EACCES: i32 = 13;
const EINVAL: i32 = 22;

fn call(fake: &mut Fake, argv0: &str, args: &[&str]) -> (u8, String, String) {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(OsStr::new(argv0), &args, fake, &mut out, &mut err);
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

#[test]
fn each_flag_reaches_the_kernel_with_its_domain() {
    let mut fake = Fake::default();
    call(&mut fake, "setarch", &["linux64", "-R", "true"]);
    call(&mut fake, "setarch", &["linux32", "-3", "true"]);
    call(&mut fake, "setarch", &["uname26", "-L", "true"]);
    call(&mut fake, "setarch", &["-RLBSTXZFI3", "--uname-2.6", "--4gb", "true"]);
    assert_eq!(fake.set, [0x0040000, 0x8000008, 0x0220000, 0x0ffe0000]);
    assert_eq!(fake.ran.len(), 4);
}

#[test]
fn a_flag_with_no_architecture_keeps_linux() {
    let mut fake = Fake::default();
    let (status, out, err) = call(&mut fake, "/usr/bin/setarch", &["-B", "cat", "f"]);
    assert_eq!((status, out.as_str(), err.as_str()), (126, "", "setarch: failed to execute cat: Permission denied\n"));
    assert_eq!(fake.set, [ADDR_LIMIT_32BIT]);
    assert_eq!(fake.ran, [vec![OsString::from("cat"), "f".into()]]);
}

#[test]
fn the_default_program_is_the_shell() {
    let mut fake = Fake { missing: true, ..Fake::default() };
    let (status, out, err) = call(&mut fake, "setarch", &["linux64", "-v"]);
    assert_eq!(status, 127);
    assert_eq!(out, "Execute command `/bin/sh'.\n");
    assert_eq!(err, "setarch: failed to execute /bin/sh: No such file or directory\n");
    assert_eq!(fake.ran, [vec![OsString::from("/bin/sh")]]);
}

#[test]
fn verbose_reports_only_the_flags_after_it() {
    // setarch linux64 -R -v -3 true: -R was read before -v.
    let mut fake = Fake::default();
    let (_, out, _) = call(&mut fake, "setarch", &["linux64", "-R", "-v", "-3", "--4gb", "true"]);
    assert_eq!(out, "Switching on ADDR_LIMIT_3GB.\nExecute command `true'.\n");
}

#[test]
fn a_refusal_names_the_architecture_or_null() {
    let mut fake = Fake { refuse: Some(EINVAL), ..Fake::default() };
    let (status, _, err) = call(&mut fake, "setarch", &["linux64", "-X", "true"]);
    assert_eq!((status, err.as_str()), (1, "setarch: failed to set personality to linux64: Invalid argument\n"));
    let (status, _, err) = call(&mut fake, "setarch", &["-X", "true"]);
    assert_eq!((status, err.as_str()), (1, "setarch: failed to set personality to (null): Invalid argument\n"));
    assert!(fake.ran.is_empty());
}

#[test]
fn another_name_is_the_architecture() {
    let mut fake = Fake::default();
    call(&mut fake, "/usr/bin/uname26", &["-R", "true"]);
    call(&mut fake, "linux64", &["linux64", "true"]);
    assert_eq!(fake.set, [UNAME26 | ADDR_NO_RANDOMIZE, PER_LINUX]);
    // The second word was the program, not an architecture.
    assert_eq!(fake.ran[1], [OsString::from("linux64"), "true".into()]);
    let (status, _, err) = call(&mut fake, "/usr/bin/linux64", &["--list"]);
    assert_eq!((status, err.as_str()), (1, "linux64: unrecognized option '--list'\nTry 'linux64 --help' for more information.\n"));
    let (_, _, err) = call(&mut fake, "linux64", &["--show"]);
    assert_eq!(err, "linux64: unrecognized option '--show'\nTry 'linux64 --help' for more information.\n");
    let (_, out, _) = call(&mut fake, "linux64", &["-V"]);
    assert!(out.starts_with("linux64 (Wonderland) "));
    let (_, out, _) = call(&mut fake, "linux64", &["-h"]);
    assert!(out.starts_with("\nUsage:\n linux64 [options] [<program> [<argument>...]]\n"));
    assert!(!out.contains("--list"));
}

#[test]
fn an_unknown_name_is_an_unknown_architecture() {
    let mut fake = Fake::default();
    let (status, _, err) = call(&mut fake, "bogus", &["true"]);
    assert_eq!((status, err.as_str()), (1, "bogus: bogus: Unrecognized architecture\n"));
    assert!(fake.set.is_empty());
}

#[cfg(target_arch = "x86_64")]
#[test]
fn x86_names_select_their_domains() {
    let mut fake = Fake::default();
    for name in ["i386", "i686", "athlon", "x86_64", "linux32"] {
        call(&mut fake, name, &["true"]);
    }
    assert_eq!(fake.set, [PER_LINUX32, PER_LINUX32, PER_LINUX32, PER_LINUX, PER_LINUX32]);
    let (_, out, _) = call(&mut fake, "setarch", &["--list"]);
    assert_eq!(out, "uname26\nlinux32\nlinux64\ni386\ni486\ni586\ni686\nathlon\nx86_64\n");
}

#[cfg(target_arch = "aarch64")]
#[test]
fn x86_names_are_unknown_on_aarch64() {
    let mut fake = Fake::default();
    let (status, _, err) = call(&mut fake, "i386", &["true"]);
    assert_eq!((status, err.as_str()), (1, "i386: i386: Unrecognized architecture\n"));
    let (_, _, err) = call(&mut fake, "setarch", &["x86_64", "true"]);
    assert_eq!(err, "setarch: x86_64: Unrecognized architecture\n");
    call(&mut fake, "setarch", &["armv7l", "true"]);
    call(&mut fake, "setarch", &["arm64", "true"]);
    assert_eq!(fake.set, [PER_LINUX32, PER_LINUX]);
}

#[test]
fn show_reads_the_current_persona() {
    let mut fake = Fake { current: PER_LINUX32 | ADDR_NO_RANDOMIZE, ..Fake::default() };
    let (status, out, _) = call(&mut fake, "setarch", &["--show"]);
    assert_eq!((status, out.as_str()), (0, "PER_LINUX32 (ADDR_NO_RANDOMIZE)\n"));
    assert!(fake.set.is_empty());
}

#[test]
fn show_names_values_as_the_reference_does() {
    for (value, text) in [
        (0x0, "PER_LINUX"),
        (0x1, "0x01"),
        (0x6, "PER_BSD"),
        (0x100, "PER_LINUX (0x00000100)"),
        (0x80000, "PER_LINUX_FDPIC"),
        (0x80008, "PER_LINUX32 (FDPIC_FUNCPTRS)"),
        (0x800000, "PER_LINUX_32BIT"),
        (0x800006, "PER_BSD (ADDR_LIMIT_32BIT)"),
        (0x4000001, "0x01 (STICKY_TIMEOUTS)"),
        (0x4100001, "PER_SVR4"),
        (0x410000f, "PER_OSF4 (MMAP_PAGE_ZERO STICKY_TIMEOUTS)"),
        (0x6000003, "PER_OSR5"),
        (0x7000003, "PER_SCOSVR3"),
        (0x8000008, "PER_LINUX32_3GB"),
        (0x0820008, "PER_LINUX32 (UNAME26 ADDR_LIMIT_32BIT)"),
        (
            0xffff_ffff,
            "0xff (UNAME26 ADDR_NO_RANDOMIZE FDPIC_FUNCPTRS MMAP_PAGE_ZERO ADDR_COMPAT_LAYOUT \
             READ_IMPLIES_EXEC ADDR_LIMIT_32BIT SHORT_INODE WHOLE_SECONDS STICKY_TIMEOUTS ADDR_LIMIT_3GB 0xf001ff00)",
        ),
    ] {
        assert_eq!(describe(value), text, "{value:#x}");
    }
}

#[test]
fn show_values_are_hexadecimal_ints() {
    assert_eq!(parse_persona(b"12"), Ok(0x12));
    assert_eq!(parse_persona(b"0X10"), Ok(0x10));
    assert_eq!(parse_persona(b"+5"), Ok(5));
    assert_eq!(parse_persona(b"-1"), Ok(0xffff_ffff));
    assert_eq!(parse_persona(b"7fffffff"), Ok(0x7fff_ffff));
    assert_eq!(parse_persona(b"80000000"), Err("Numerical result out of range"));
    assert_eq!(parse_persona(b"0xffffffff"), Err("Numerical result out of range"));
    assert_eq!(parse_persona(b"ffffffffffffffffffff"), Err("Numerical result out of range"));
    for bad in [&b""[..], b"x10", b"10g", b"0x", b"-"] {
        assert_eq!(parse_persona(bad), Err(""), "{bad:?}");
    }
}

#[test]
fn help_and_version() {
    let mut fake = Fake::default();
    let (status, out, _) = call(&mut fake, "setarch", &["--help"]);
    assert_eq!(status, 0);
    assert!(out.starts_with("\nUsage:\n setarch [<arch>] [options] [<program> [<argument>...]]\n"));
    assert!(out.contains("--show[=persona]"));
    let (status, out, _) = call(&mut fake, "setarch", &["--version"]);
    assert_eq!(status, 0);
    assert!(out.starts_with("setarch (Wonderland) "));
}
