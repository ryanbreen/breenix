//! enosys(1): run a program for which chosen system calls fail, through a
//! seccomp(2) filter.
//!
//! The filter is the classic BPF program util-linux 2.41.5's `enosys --dump`
//! writes for the same options, observed as a black box on x86_64 and
//! aarch64. It reads struct seccomp_data (seccomp(2)): the call number at
//! byte 0, the architecture at 4, and six 64-bit arguments from 16 on.
#![forbid(unsafe_code)]
mod table;

use bu_opt::{Arg::*, Spec};
use bu_sys::privilege::Instruction;
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

const NAME: &str = "enosys";

// errno(3), Linux's numbers, which the filter answers with.
const ENOTTY: u16 = 25;
const ENOSYS: u16 = 38;
/// The largest error number a system call can return.
const MAX_ERROR: i64 = 4095;

/// The kernel's stopping status: it lacks what the command needs.
const UNAVAILABLE: u8 = 2;

const TABLE: &[Spec] = &[
    Spec::new("syscall", Some('s'), Required),
    Spec::new("ioctl", Some('i'), Required),
    Spec::new("list", Some('l'), Flag),
    Spec::new("list-ioctl", Some('m'), Flag),
    Spec::new("dump", Some('d'), Optional),
    Spec::new("help", Some('h'), Flag),
    Spec::new("version", Some('V'), Flag),
];

const HELP: &str = "
Usage:
 enosys [options] [--] PROGRAM [ARGUMENT]...

Run a program for which chosen system calls fail.

Options:
 -s, --syscall CALL[:ERROR]    make a system call fail, with ENOSYS by default
 -i, --ioctl REQUEST[:ERROR]   make an ioctl fail, with ENOTTY by default
 -l, --list                    list the system calls known by name
 -m, --list-ioctl              list the ioctls known by name
 -d, --dump[=FILE]             write the filter to standard output or FILE

 -h, --help                    show this help and exit
 -V, --version                 show the version and exit

See enosys(1).
";

/// The ioctls known by name. FIOCLEX is the rust-lang libc crate's constant.
const IOCTLS: &[(&str, u64)] = &[("FIOCLEX", 0x5451)];

/// The numbers that differ between architectures.
#[derive(Clone, Copy)]
struct Machine {
    /// The AUDIT_ARCH value in struct seccomp_data.
    audit: u32,
    call: fn(&(&'static str, i16, i16)) -> i16,
}
#[cfg_attr(target_arch = "aarch64", allow(dead_code))]
const X86_64: Machine = Machine { audit: 0xc000_003e, call: |row| row.1 };
#[cfg_attr(target_arch = "x86_64", allow(dead_code))]
const AARCH64: Machine = Machine { audit: 0xc000_00b7, call: |row| row.2 };
#[cfg(target_arch = "x86_64")]
const HOST: Machine = X86_64;
#[cfg(not(target_arch = "x86_64"))]
const HOST: Machine = AARCH64;

impl Machine {
    fn calls(self) -> impl Iterator<Item = (&'static str, u64)> {
        table::CALLS.iter().map(move |row| (row.0, (self.call)(row))).filter(|row| row.1 >= 0).map(|(n, v)| (n, v as u64))
    }
    fn number(self, name: &str) -> u64 {
        self.calls().find(|(known, _)| *known == name).map_or(u64::MAX, |(_, number)| number)
    }
}

/// A system call or ioctl, and the error it fails with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Block {
    number: u64,
    error: u16,
}

/// `NAME` or `NUMBER`, with an optional `:ERROR`.
fn block(arg: &OsStr, names: impl Iterator<Item = (&'static str, u64)>, error: u16) -> Result<Block, String> {
    let text = arg.to_string_lossy();
    let (name, code) = match text.split_once(':') {
        Some((name, code)) => (name, Some(code)),
        None => (&*text, None),
    };
    let decimal = |text: &str, max| bu_intarg::decimal(OsStr::new(text), 0, max).ok();
    let number = names
        .into_iter()
        .find(|(known, _)| *known == name)
        .map(|(_, number)| number)
        .or_else(|| decimal(name, i64::MAX).map(|n| n as u64))
        .ok_or_else(|| format!("Unknown syscall: '{name}'"))?;
    let error = match code {
        None => error,
        Some(code) => table::ERRORS
            .iter()
            .find(|(known, _)| *known == code)
            .map(|(_, number)| *number)
            .or_else(|| decimal(code, MAX_ERROR).map(|n| n as u16))
            .ok_or_else(|| format!("Unknown errno: '{code}'"))?,
    };
    Ok(Block { number, error })
}

// The classic BPF operations the filter uses (seccomp(2)): load a 32-bit
// word, jump if it equals a value, and return a verdict.
const LOAD: u16 = 0x20;
const JUMP_EQUAL: u16 = 0x15;
const RETURN: u16 = 0x06;
const ALLOW: u32 = 0x7fff_0000;
const TRAP: u32 = 0x0003_0000;
const ERROR: u32 = 0x0005_0000;

const CALL_NUMBER: u32 = 0;
const ARCHITECTURE: u32 = 4;
const fn argument(index: u32) -> u32 {
    16 + 8 * index
}

fn step(code: u16, jump_true: u8, jump_false: u8, value: u32) -> Instruction {
    Instruction { code, jump_true, jump_false, value }
}

/// Continue with the next two steps only if a 64-bit argument has this value,
/// and otherwise skip the one step after them.
fn argument_equals(filter: &mut Vec<Instruction>, index: u32, value: u64) {
    filter.push(step(LOAD, 0, 0, argument(index)));
    filter.push(step(JUMP_EQUAL, 0, 3, value as u32));
    filter.push(step(LOAD, 0, 0, argument(index) + 4));
    filter.push(step(JUMP_EQUAL, 0, 1, (value >> 32) as u32));
}

/// The filter for these blocks. `environment` is the address of the
/// environment that this process passes to execve(2): with that call blocked,
/// it still lets the program start.
fn filter(machine: Machine, calls: &[Block], ioctls: &[Block], environment: u64) -> Vec<Instruction> {
    let mut filter = vec![
        step(LOAD, 0, 0, ARCHITECTURE),
        step(JUMP_EQUAL, 1, 0, machine.audit),
        step(RETURN, 0, 0, TRAP),
        step(LOAD, 0, 0, CALL_NUMBER),
    ];
    let execve = machine.number("execve");
    if calls.iter().any(|block| block.number == execve) {
        filter.push(step(JUMP_EQUAL, 0, 5, execve as u32));
        argument_equals(&mut filter, 2, environment);
        filter.push(step(RETURN, 0, 0, ALLOW));
        filter.push(step(LOAD, 0, 0, CALL_NUMBER));
    }
    // The last block given comes first, so it wins over an earlier one.
    for block in calls.iter().rev() {
        filter.push(step(JUMP_EQUAL, 0, 1, block.number as u32));
        filter.push(step(RETURN, 0, 0, ERROR | u32::from(block.error)));
    }
    if !ioctls.is_empty() {
        filter.push(step(JUMP_EQUAL, 1, 0, machine.number("ioctl") as u32));
        filter.push(step(RETURN, 0, 0, ALLOW));
        for block in ioctls.iter().rev() {
            argument_equals(&mut filter, 1, block.number);
            filter.push(step(RETURN, 0, 0, ERROR | u32::from(block.error)));
        }
    }
    filter.push(step(RETURN, 0, 0, ALLOW));
    filter
}

/// What the command asks of the system.
pub trait Kernel {
    fn write_file(&mut self, path: &OsStr, bytes: &[u8]) -> io::Result<()>;
    fn seccomp_mode(&mut self) -> io::Result<i32>;
    fn set_no_new_privs(&mut self) -> io::Result<()>;
    fn install(&mut self, filter: &[Instruction]) -> io::Result<()>;
    /// The address of the environment `exec` passes.
    fn environment(&self) -> u64;
    /// Replace this process, searching PATH; return only on failure.
    fn exec(&mut self, words: &[&OsStr]) -> io::Error;
}

struct System(bu_sys::shell::Environment);
impl Kernel for System {
    fn write_file(&mut self, path: &OsStr, bytes: &[u8]) -> io::Result<()> {
        std::fs::write(path, bytes)
    }
    fn seccomp_mode(&mut self) -> io::Result<i32> {
        bu_sys::privilege::seccomp_mode()
    }
    fn set_no_new_privs(&mut self) -> io::Result<()> {
        bu_sys::privilege::set_no_new_privs()
    }
    fn install(&mut self, filter: &[Instruction]) -> io::Result<()> {
        bu_sys::privilege::filter_system_calls(filter)
    }
    fn environment(&self) -> u64 {
        self.0.address()
    }
    fn exec(&mut self, words: &[&OsStr]) -> io::Error {
        self.0.exec(words)
    }
}

/// Run enosys with `args`, its arguments after its name.
pub fn run(args: &[OsString], kernel: &mut dyn Kernel, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    run_on(HOST, args, kernel, out, err)
}

fn run_on(machine: Machine, args: &[OsString], kernel: &mut dyn Kernel, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    const TRY: &str = "Try 'enosys --help' for more information.";
    let mut fail = |message: String, status: u8| {
        let _ = writeln!(err, "{NAME}: {message}");
        status
    };
    // The program's own options follow it, so parsing stops at an operand.
    let parsed = match bu_opt::parse_native(TABLE, args, true, |_| false) {
        Ok(parsed) => parsed,
        Err(reason) => return fail(format!("{}\n{TRY}", reason.to_string_lossy()), 1),
    };
    let (mut calls, mut ioctls, mut dump) = (Vec::new(), Vec::new(), None);
    for option in &parsed.options {
        let list: Vec<(&str, u64)> = match option.name {
            "help" => return u8::from(out.write_all(HELP.as_bytes()).is_err()),
            "version" => {
                return u8::from(writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION"))).is_err())
            }
            "list" => machine.calls().collect(),
            "list-ioctl" => IOCTLS.to_vec(),
            "dump" => {
                // `-d=FILE` works as `--dump=FILE` does.
                let value = option.value.map(|file| file.as_bytes().strip_prefix(b"=").unwrap_or(file.as_bytes()));
                dump = Some(value.map(OsStr::from_bytes));
                continue;
            }
            name => {
                let value = option.value.unwrap_or_default();
                let result = if name == "syscall" {
                    block(value, machine.calls(), ENOSYS).map(|b| calls.push(b))
                } else {
                    block(value, IOCTLS.iter().copied(), ENOTTY).map(|b| ioctls.push(b))
                };
                if let Err(message) = result {
                    return fail(message, 1);
                }
                continue;
            }
        };
        for (name, number) in list {
            if writeln!(out, "{number:5} {name}").is_err() {
                return 1;
            }
        }
        return 0;
    }
    let filter = filter(machine, &calls, &ioctls, kernel.environment());
    if let Some(file) = dump {
        let bytes: Vec<u8> = filter.iter().flat_map(|step| step.to_bytes()).collect();
        let result = match file {
            Some(path) => kernel.write_file(path, &bytes).map_err(|e| (format!("open {}", path.to_string_lossy()), e)),
            None => out.write_all(&bytes).and_then(|()| out.flush()).map_err(|e| ("write filter".into(), e)),
        };
        if let Err((action, e)) = result {
            return fail(format!("Could not {action}: {}", bu_diag::file_error(&e)), 1);
        }
        // With no program, or with the filter on standard output, that is all.
        if file.is_none() || parsed.operands.is_empty() {
            return 0;
        }
    }
    if parsed.operands.is_empty() {
        let _ = writeln!(err, "{TRY}");
        return 1;
    }
    let result = kernel
        .seccomp_mode()
        .map_err(|e| ("Seccomp non-functional", e))
        .and_then(|_| kernel.set_no_new_privs().map_err(|e| ("Could not run prctl(PR_SET_NO_NEW_PRIVS)", e)))
        .and_then(|()| kernel.install(&filter).map_err(|e| ("Could not seccomp filter", e)));
    let (action, error) = match result {
        Ok(()) => ("Could not exec", kernel.exec(&parsed.operands)),
        Err(failure) => failure,
    };
    fail(format!("{action}: {}", bu_diag::file_error(&error)), UNAVAILABLE)
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let mut system = System(bu_sys::shell::Environment::current());
    run(&args, &mut system, &mut bu_sys::Stdout, &mut io::stderr().lock()).into()
}

#[cfg(test)]
mod tests;
