//! setarch(8): run a program with another execution domain or personality
//! flags, through personality(2). The names linux32, linux64, uname26, i386,
//! and x86_64 are this package too: invoked under one of them, the name is
//! the architecture.
//!
//! The flag values are the rust-lang libc crate's Linux bindings
//! (ADDR_NO_RANDOMIZE through ADDR_LIMIT_3GB); UNAME26 (0x0020000) and
//! FDPIC_FUNCPTRS (0x0080000), which the crate lacks, and the named
//! personalities `--show` prints, are setarch(8)'s and personality(2)'s
//! names as util-linux 2.41.5's setarch shows them, observed as a black box
//! (`setarch --show=VALUE` for each value). The architecture lists are what
//! that setarch's `--list` prints on aarch64 and x86_64 hosts.
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

const PER_LINUX: u32 = 0x0000;
const PER_LINUX32: u32 = 0x0008;
const PER_MASK: u32 = 0x00ff;
/// personality(2): this value only reads the current persona.
const QUERY: u32 = 0xffff_ffff;

const UNAME26: u32 = 0x0020000;
const ADDR_NO_RANDOMIZE: u32 = 0x0040000;
const FDPIC_FUNCPTRS: u32 = 0x0080000;
const MMAP_PAGE_ZERO: u32 = 0x0100000;
const ADDR_COMPAT_LAYOUT: u32 = 0x0200000;
const READ_IMPLIES_EXEC: u32 = 0x0400000;
const ADDR_LIMIT_32BIT: u32 = 0x0800000;
const SHORT_INODE: u32 = 0x1000000;
const WHOLE_SECONDS: u32 = 0x2000000;
const STICKY_TIMEOUTS: u32 = 0x4000000;
const ADDR_LIMIT_3GB: u32 = 0x8000000;

/// The flags `--show` names, in ascending bit order.
const FLAGS: &[(u32, &str)] = &[
    (UNAME26, "UNAME26"),
    (ADDR_NO_RANDOMIZE, "ADDR_NO_RANDOMIZE"),
    (FDPIC_FUNCPTRS, "FDPIC_FUNCPTRS"),
    (MMAP_PAGE_ZERO, "MMAP_PAGE_ZERO"),
    (ADDR_COMPAT_LAYOUT, "ADDR_COMPAT_LAYOUT"),
    (READ_IMPLIES_EXEC, "READ_IMPLIES_EXEC"),
    (ADDR_LIMIT_32BIT, "ADDR_LIMIT_32BIT"),
    (SHORT_INODE, "SHORT_INODE"),
    (WHOLE_SECONDS, "WHOLE_SECONDS"),
    (STICKY_TIMEOUTS, "STICKY_TIMEOUTS"),
    (ADDR_LIMIT_3GB, "ADDR_LIMIT_3GB"),
];

/// The personalities `--show` names: a value equal to one of these shows
/// its name alone.
const PERSONALITIES: &[(u32, &str)] = &[
    (PER_LINUX, "PER_LINUX"),
    (ADDR_LIMIT_32BIT, "PER_LINUX_32BIT"),
    (FDPIC_FUNCPTRS, "PER_LINUX_FDPIC"),
    (0x0001 | STICKY_TIMEOUTS | MMAP_PAGE_ZERO, "PER_SVR4"),
    (0x0002 | STICKY_TIMEOUTS | SHORT_INODE, "PER_SVR3"),
    (0x0003 | STICKY_TIMEOUTS | WHOLE_SECONDS | SHORT_INODE, "PER_SCOSVR3"),
    (0x0003 | STICKY_TIMEOUTS | WHOLE_SECONDS, "PER_OSR5"),
    (0x0004 | STICKY_TIMEOUTS | SHORT_INODE, "PER_WYSEV386"),
    (0x0005 | STICKY_TIMEOUTS, "PER_ISCR4"),
    (0x0006, "PER_BSD"),
    (0x0006 | STICKY_TIMEOUTS, "PER_SUNOS"),
    (0x0007 | STICKY_TIMEOUTS | SHORT_INODE, "PER_XENIX"),
    (PER_LINUX32, "PER_LINUX32"),
    (PER_LINUX32 | ADDR_LIMIT_3GB, "PER_LINUX32_3GB"),
    (0x0009 | STICKY_TIMEOUTS, "PER_IRIX32"),
    (0x000a | STICKY_TIMEOUTS, "PER_IRIXN32"),
    (0x000b | STICKY_TIMEOUTS, "PER_IRIX64"),
    (0x000c, "PER_RISCOS"),
    (0x000d | STICKY_TIMEOUTS, "PER_SOLARIS"),
    (0x000e | STICKY_TIMEOUTS | MMAP_PAGE_ZERO, "PER_UW7"),
    (0x000f, "PER_OSF4"),
    (0x0010, "PER_HPUX"),
];

/// The architectures this host's setarch knows, in `--list` order, with the
/// execution domain each selects. uname26 also turns on UNAME26.
#[cfg(target_arch = "x86_64")]
const ARCHES: &[(&str, u32)] = &[
    ("uname26", PER_LINUX | UNAME26),
    ("linux32", PER_LINUX32),
    ("linux64", PER_LINUX),
    ("i386", PER_LINUX32),
    ("i486", PER_LINUX32),
    ("i586", PER_LINUX32),
    ("i686", PER_LINUX32),
    ("athlon", PER_LINUX32),
    ("x86_64", PER_LINUX),
];
#[cfg(target_arch = "aarch64")]
const ARCHES: &[(&str, u32)] = &[
    ("uname26", PER_LINUX | UNAME26),
    ("linux32", PER_LINUX32),
    ("linux64", PER_LINUX),
    ("armv7l", PER_LINUX32),
    ("armv8l", PER_LINUX32),
    ("armh", PER_LINUX32),
    ("arm", PER_LINUX32),
    ("arm64", PER_LINUX),
    ("aarch64", PER_LINUX),
];
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const ARCHES: &[(&str, u32)] = &[
    ("uname26", PER_LINUX | UNAME26),
    ("linux32", PER_LINUX32),
    ("linux64", PER_LINUX),
];

const OPTIONS: &str = " -B, --32bit              turn on ADDR_LIMIT_32BIT
 -F, --fdpic-funcptrs     turn on FDPIC_FUNCPTRS: function pointers name descriptors
 -I, --short-inode        turn on SHORT_INODE
 -L, --addr-compat-layout turn on ADDR_COMPAT_LAYOUT, the legacy address space layout
 -R, --addr-no-randomize  turn on ADDR_NO_RANDOMIZE: no address space randomization
 -S, --whole-seconds      turn on WHOLE_SECONDS
 -T, --sticky-timeouts    turn on STICKY_TIMEOUTS
 -X, --read-implies-exec  turn on READ_IMPLIES_EXEC
 -Z, --mmap-page-zero     turn on MMAP_PAGE_ZERO
 -3, --3gb                turn on ADDR_LIMIT_3GB, a 3 GB address space
     --4gb                accepted and ignored
     --uname-2.6          turn on UNAME26: uname(2) reports a 2.6 release
 -v, --verbose            report each flag turned on and the program run
";

/// What the command asks of the kernel.
pub trait Kernel {
    /// personality(2): set the persona and return the previous one.
    fn personality(&mut self, persona: u32) -> io::Result<u32>;
    /// Replace this process with `program`, searching PATH; return only on
    /// failure.
    fn exec(&mut self, program: &OsStr, args: &[&OsStr]) -> io::Error;
}

struct System;
impl Kernel for System {
    fn personality(&mut self, persona: u32) -> io::Result<u32> {
        bu_sys::persona::personality(persona)
    }
    fn exec(&mut self, program: &OsStr, args: &[&OsStr]) -> io::Error {
        use std::os::unix::process::CommandExt;
        let mut command = std::process::Command::new(program);
        command.args(args);
        bu_sys::preserve_sigpipe(&mut command).exec()
    }
}

/// `--show`'s text for one persona: the personality's name, or the domain's
/// with the flags after it in parentheses, unknown bits in hexadecimal.
pub fn describe(persona: u32) -> String {
    if let Some((_, name)) = PERSONALITIES.iter().find(|(value, _)| *value == persona) {
        return (*name).to_owned();
    }
    let domain = persona & PER_MASK;
    let mut text = match PERSONALITIES.iter().find(|(value, _)| *value == domain) {
        Some((_, name)) => (*name).to_owned(),
        None => format!("0x{domain:02x}"),
    };
    let mut rest = persona & !PER_MASK;
    if rest != 0 {
        let mut words = Vec::new();
        for (bit, name) in FLAGS {
            if rest & bit != 0 {
                words.push((*name).to_owned());
                rest &= !bit;
            }
        }
        if rest != 0 {
            words.push(format!("0x{rest:08x}"));
        }
        text += &format!(" ({})", words.join(" "));
    }
    text
}

/// `--show=VALUE`: hexadecimal as strtol(3) reads it in base 16 (an optional
/// sign and `0x`), within the range of an int.
fn parse_persona(text: &[u8]) -> Result<u32, &'static str> {
    let (negative, digits) = match text.split_first() {
        Some((b'-', rest)) => (true, rest),
        Some((b'+', rest)) => (false, rest),
        _ => (false, text),
    };
    let digits = match digits {
        [b'0', b'x' | b'X', rest @ ..] if rest.first().is_some_and(u8::is_ascii_hexdigit) => rest,
        _ => digits,
    };
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_hexdigit) {
        return Err("");
    }
    let mut value: i64 = 0;
    for &digit in digits {
        value = value * 16 + i64::from((digit as char).to_digit(16).unwrap());
        if value > i64::from(u32::MAX) + 1 {
            break;
        }
    }
    let value = if negative { -value } else { value };
    i32::try_from(value).map(|v| v as u32).map_err(|_| "Numerical result out of range")
}

struct Out<'a> {
    name: String,
    out: &'a mut dyn Write,
    err: &'a mut dyn Write,
}

impl Out<'_> {
    fn fail(&mut self, message: impl std::fmt::Display) -> u8 {
        let _ = writeln!(self.err, "{}: {message}", self.name);
        1
    }
    fn usage(&mut self, reason: impl std::fmt::Display) -> u8 {
        let _ = writeln!(self.err, "{}: {reason}\nTry '{} --help' for more information.", self.name, self.name);
        1
    }
}

fn base_name(argv0: &OsStr) -> String {
    let bytes = argv0.as_bytes();
    let name = bytes.rsplit(|&b| b == b'/').next().unwrap_or(bytes);
    String::from_utf8_lossy(name).into_owned()
}

/// Run setarch with `args` after `argv0`, the name it was invoked by.
pub fn run(argv0: &OsStr, args: &[OsString], kernel: &mut dyn Kernel, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let name = base_name(argv0);
    let mut io = Out { name: name.clone(), out, err };
    // Invoked as setarch, a first word that is not an option names the
    // architecture; invoked under another name, that name does.
    let full = name == "setarch";
    let (arch, args) = if !full {
        (Some(name.clone().into_bytes()), args)
    } else {
        match args.split_first() {
            Some((word, rest)) if !word.as_bytes().starts_with(b"-") => (Some(word.as_bytes().to_vec()), rest),
            _ => (None, args),
        }
    };
    let mut table = vec![
        Spec::new("help", Some('h'), Flag),
        Spec::new("version", Some('V'), Flag),
        Spec::new("verbose", Some('v'), Flag),
        Spec::new("addr-no-randomize", Some('R'), Flag),
        Spec::new("fdpic-funcptrs", Some('F'), Flag),
        Spec::new("mmap-page-zero", Some('Z'), Flag),
        Spec::new("addr-compat-layout", Some('L'), Flag),
        Spec::new("read-implies-exec", Some('X'), Flag),
        Spec::new("32bit", Some('B'), Flag),
        Spec::new("short-inode", Some('I'), Flag),
        Spec::new("whole-seconds", Some('S'), Flag),
        Spec::new("sticky-timeouts", Some('T'), Flag),
        Spec::new("3gb", Some('3'), Flag),
        Spec::new("4gb", None, Flag),
        Spec::new("uname-2.6", None, Flag),
    ];
    if full {
        table.push(Spec::new("list", None, Flag));
        table.push(Spec::new("show", None, Optional));
    }
    // The program's own options follow it, so parsing stops at an operand.
    let parsed = match bu_opt::parse_native(&table, args, true, |_| false) {
        Ok(parsed) => parsed,
        Err(reason) => return io.usage(reason.to_string_lossy()),
    };
    let (mut verbose, mut flags) = (false, 0u32);
    // Each option takes effect as it is read: --list and --show answer at
    // once, and -v reports only the flags that follow it.
    for option in &parsed.options {
        let flag = match option.name {
            "help" => {
                let _ = write!(io.out, "\nUsage:\n {name} {}[options] [<program> [<argument>...]]\n\nRun a program with another execution domain or personality flags.\n\nOptions:\n{OPTIONS}", if full { "[<arch>] " } else { "" });
                if full {
                    let _ = io.out.write_all(b"     --list               list the architectures this host knows, and exit\n     --show[=persona]     show the current persona, or the hexadecimal one given, and exit\n");
                }
                let _ = io.out.write_all(b"\n -h, --help               show this help and exit\n -V, --version            show the version and exit\n\nSee setarch(8).\n");
                return 0;
            }
            "version" => {
                let _ = writeln!(io.out, "{}", bu_diag::version_line(&name, env!("CARGO_PKG_VERSION")));
                return 0;
            }
            "verbose" => {
                verbose = true;
                continue;
            }
            "list" => {
                for (arch, _) in ARCHES {
                    let _ = writeln!(io.out, "{arch}");
                }
                return 0;
            }
            "show" => {
                let persona = match option.value {
                    Some(text) => match parse_persona(text.as_bytes()) {
                        Ok(persona) => persona,
                        Err(reason) => {
                            let text = text.to_string_lossy();
                            return io.fail(if reason.is_empty() {
                                format!("could not parse personality: '{text}'")
                            } else {
                                format!("could not parse personality: '{text}': {reason}")
                            });
                        }
                    },
                    None => match kernel.personality(QUERY) {
                        Ok(persona) => persona,
                        Err(e) => return io.fail(format!("failed to get personality: {}", bu_diag::file_error(&e))),
                    },
                };
                let _ = writeln!(io.out, "{}", describe(persona));
                return 0;
            }
            "4gb" => continue,
            "addr-no-randomize" => ADDR_NO_RANDOMIZE,
            "fdpic-funcptrs" => FDPIC_FUNCPTRS,
            "mmap-page-zero" => MMAP_PAGE_ZERO,
            "addr-compat-layout" => ADDR_COMPAT_LAYOUT,
            "read-implies-exec" => READ_IMPLIES_EXEC,
            "32bit" => ADDR_LIMIT_32BIT,
            "short-inode" => SHORT_INODE,
            "whole-seconds" => WHOLE_SECONDS,
            "sticky-timeouts" => STICKY_TIMEOUTS,
            "3gb" => ADDR_LIMIT_3GB,
            "uname-2.6" => UNAME26,
            _ => unreachable!(),
        };
        flags |= flag;
        if verbose {
            let label = FLAGS.iter().find(|(bit, _)| *bit == flag).map_or("", |(_, label)| label);
            let _ = writeln!(io.out, "Switching on {label}.");
        }
    }
    let persona = match &arch {
        None if flags == 0 => return io.fail("no architecture argument or personality flags specified"),
        None => PER_LINUX | flags,
        Some(word) => match ARCHES.iter().find(|(known, _)| known.as_bytes() == word.as_slice()) {
            Some((_, domain)) => domain | flags,
            None => return io.fail(format!("{}: Unrecognized architecture", String::from_utf8_lossy(word))),
        },
    };
    if let Err(e) = kernel.personality(persona) {
        let target = arch.as_deref().map_or("(null)".into(), String::from_utf8_lossy);
        return io.fail(format!("failed to set personality to {target}: {}", bu_diag::file_error(&e)));
    }
    let (program, rest): (&OsStr, &[&OsStr]) = match parsed.operands.split_first() {
        Some((program, rest)) => (program, rest),
        None => (OsStr::new("/bin/sh"), &[]),
    };
    if verbose {
        let _ = io.out.write_all(b"Execute command `");
        let _ = io.out.write_all(program.as_bytes());
        let _ = io.out.write_all(b"'.\n");
    }
    if io.out.flush().is_err() {
        return 1;
    }
    let error = kernel.exec(program, rest);
    let _ = io.fail(format!("failed to execute {}: {}", program.to_string_lossy(), bu_diag::file_error(&error)));
    if error.kind() == io::ErrorKind::NotFound {
        127
    } else {
        126
    }
}

pub fn main(mut argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let argv0 = argv.next().unwrap_or_else(|| "setarch".into());
    let args: Vec<_> = argv.collect();
    let status = run(&argv0, &args, &mut System, &mut bu_sys::Stdout, &mut io::stderr().lock());
    status.into()
}

#[cfg(test)]
mod tests;
