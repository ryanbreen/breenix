//! peekfd(1): show what a running process reads and writes, through
//! ptrace(2).
//!
//! The interface is peekfd(1)'s, and the output is what psmisc 23.7's peekfd
//! writes, observed as a black box.
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use bu_sys::trace::{self, Registers, Stop};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    io::{self, Write},
    process::ExitCode,
};

const NAME: &str = "peekfd";
const TRY: &str = "Try 'peekfd --help' for more information.";

// signal(7): the signal of a system-call stop that is not marked as one.
const SIGTRAP: i32 = 5;

const TABLE: &[Spec] = &[
    Spec::new("eight-bit-clean", Some('8'), Flag),
    Spec::new("no-headers", Some('n'), Flag),
    Spec::new("follow", Some('c'), Flag),
    Spec::new("tgid", Some('t'), Flag),
    Spec::new("duplicates-removed", Some('d'), Flag),
    Spec::new("version", Some('V'), Flag),
    Spec::new("help", Some('h'), Flag),
];

const HELP: &str = "
Usage:
 peekfd [options] PID [FD]...

Show what a running process reads and writes, on each FD or on every file
descriptor, until it ends or peekfd is interrupted.

Options:
 -8, --eight-bit-clean      write the bytes as they are
 -n, --no-headers           do not say which descriptor the bytes are from
 -c, --follow               show new child processes too
 -t, --tgid                 show every thread of the process
 -d, --duplicates-removed   leave out bytes equal to those just shown

 -h, --help                 show this help and exit
 -V, --version              show the version and exit

See peekfd(1).
";

/// What peekfd asks of the kernel.
trait Kernel {
    fn threads(&mut self, pid: i32) -> io::Result<Vec<i32>>;
    fn attach(&mut self, thread: i32) -> io::Result<()>;
    fn detach(&mut self, thread: i32, signal: i32) -> io::Result<()>;
    fn set_options(&mut self, thread: i32, follow: bool) -> io::Result<()>;
    fn resume(&mut self, thread: i32, signal: i32) -> io::Result<()>;
    fn wait(&mut self, thread: Option<i32>) -> io::Result<(i32, Stop)>;
    fn registers(&mut self, thread: i32) -> io::Result<Registers>;
    fn read_memory(&mut self, thread: i32, address: u64, len: usize) -> Vec<u8>;
}

struct System;

impl Kernel for System {
    fn threads(&mut self, pid: i32) -> io::Result<Vec<i32>> {
        let mut threads = Vec::new();
        for entry in std::fs::read_dir(format!("/proc/{pid}/task"))? {
            threads.extend(entry?.file_name().to_str().and_then(|name| name.parse::<i32>().ok()));
        }
        threads.sort_unstable();
        Ok(threads)
    }
    fn attach(&mut self, thread: i32) -> io::Result<()> {
        trace::attach(thread)
    }
    fn detach(&mut self, thread: i32, signal: i32) -> io::Result<()> {
        trace::detach(thread, signal)
    }
    fn set_options(&mut self, thread: i32, follow: bool) -> io::Result<()> {
        trace::set_options(thread, follow)
    }
    fn resume(&mut self, thread: i32, signal: i32) -> io::Result<()> {
        trace::resume(thread, signal)
    }
    fn wait(&mut self, thread: Option<i32>) -> io::Result<(i32, Stop)> {
        trace::wait(thread)
    }
    fn registers(&mut self, thread: i32) -> io::Result<Registers> {
        trace::registers(thread)
    }
    fn read_memory(&mut self, thread: i32, address: u64, len: usize) -> Vec<u8> {
        trace::read_memory(thread, address, len)
    }
}

/// The next stop, whatever signals this process gets.
fn wait(kernel: &mut dyn Kernel, thread: Option<i32>) -> io::Result<(i32, Stop)> {
    loop {
        match kernel.wait(thread) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

/// A traced thread.
struct Thread {
    /// The kernel marks its system-call stops.
    marked: bool,
    /// The SIGSTOP that tracing sends it is still to come.
    starting: bool,
    /// The system call it is in, as it was at the start.
    call: Option<Registers>,
    /// The signal to give it when it runs again.
    signal: i32,
}

/// What to show, and what was shown last.
#[derive(Default)]
struct Show {
    raw: bool,
    no_headers: bool,
    threads: bool,
    no_duplicates: bool,
    descriptors: Vec<i32>,
    header: Option<(bool, i32, i32)>,
    last: Vec<u8>,
}

impl Show {
    fn data(&mut self, thread: i32, write: bool, fd: i32, bytes: Vec<u8>, out: &mut dyn Write) -> io::Result<()> {
        let mut text = Vec::new();
        let header = Some((write, fd, if self.threads { thread } else { 0 }));
        if !self.no_headers && self.header != header {
            self.header = header;
            let action = if write { "writing" } else { "reading" };
            write!(text, "\n{action} fd {fd}")?;
            if self.threads {
                write!(text, " (thread {thread})")?;
            }
            text.extend(b":\n");
        }
        // Bytes left out still have their header, as in the reference.
        if self.no_duplicates && bytes == self.last {
        } else if self.raw {
            text.extend(&bytes);
        } else {
            for &byte in &bytes {
                match byte {
                    0 => {}
                    b' '..=b'~' | b'\n' => text.push(byte),
                    b'\r' => text.push(b'\n'),
                    0x7f => text.push(8),
                    _ => write!(text, " [{byte:02x}] ")?,
                }
            }
        }
        self.last = bytes;
        out.write_all(&text)?;
        out.flush()
    }
}

/// Why peekfd stops early.
enum Failure {
    Attach,
    Follow(io::Error),
    Output(io::Error),
}

struct Tracer<'a> {
    kernel: &'a mut dyn Kernel,
    threads: BTreeMap<i32, Thread>,
}

impl Tracer<'_> {
    /// Trace a thread, and leave it stopped.
    fn attach(&mut self, id: i32, follow: bool) -> Result<(), Failure> {
        self.kernel.attach(id).map_err(|_| Failure::Attach)?;
        let mut thread = Thread { marked: false, starting: false, call: None, signal: 0 };
        // Another signal can come before the SIGSTOP of PTRACE_ATTACH.
        match wait(self.kernel, Some(id)) {
            Ok((_, Stop::Signal(trace::STOP))) => {}
            Ok((_, Stop::Signal(signal))) => (thread.starting, thread.signal) = (true, signal),
            _ => return Err(Failure::Attach),
        }
        let options = self.kernel.set_options(id, follow);
        thread.marked = options.is_ok();
        self.threads.insert(id, thread);
        match options {
            Err(e) if follow => Err(Failure::Follow(e)),
            _ => Ok(()),
        }
    }

    fn attach_all(&mut self, pid: i32, whole: bool, follow: bool) -> Result<(), Failure> {
        let ids = if whole { self.kernel.threads(pid).map_err(|_| Failure::Attach)? } else { vec![pid] };
        for id in ids {
            match self.attach(id, follow) {
                // Any other thread can end meanwhile.
                Err(Failure::Attach) if id != pid => {}
                result => result?,
            }
        }
        Ok(())
    }

    /// Let every thread go. Each is stopped.
    fn release(&mut self) {
        for (&id, thread) in &self.threads {
            let _ = self.kernel.detach(id, thread.signal);
        }
    }

    /// Show the threads' reads and writes until all of them end.
    fn watch(&mut self, show: &mut Show, out: &mut dyn Write) -> Result<(), Failure> {
        for (&id, thread) in &self.threads {
            // One that was killed meanwhile reports its end below.
            let _ = self.kernel.resume(id, thread.signal);
        }
        // An error means that no traced thread is left.
        while let Ok((id, stop)) = wait(self.kernel, None) {
            // A new child is traced with its parent's options, and stops first.
            let new = Thread { marked: true, starting: true, call: None, signal: 0 };
            let thread = self.threads.entry(id).or_insert(new);
            let mut signal = 0;
            match stop {
                Stop::Gone => {
                    self.threads.remove(&id);
                    continue;
                }
                Stop::Program => thread.call = Some(Registers::default()),
                Stop::Signal(trace::STOP) if thread.starting => thread.starting = false,
                Stop::Signal(number) if thread.marked || number != SIGTRAP => signal = number,
                Stop::Signal(_) | Stop::SystemCall => {
                    let registers = self.kernel.registers(id).ok();
                    match (thread.call.take(), registers) {
                        (None, entry) => thread.call = entry,
                        (Some(call), Some(exit)) => self.show(id, call, exit.result, show, out)?,
                        (Some(_), None) => {}
                    }
                }
            }
            let _ = self.kernel.resume(id, signal);
        }
        Ok(())
    }

    /// Show a system call that has ended.
    fn show(&mut self, id: i32, call: Registers, result: i64, show: &mut Show, out: &mut dyn Write) -> Result<(), Failure> {
        let [read, write] = trace::READ_WRITE;
        let fd = call.args[0] as i32;
        let wanted = show.descriptors.is_empty() || show.descriptors.contains(&fd);
        if result <= 0 || !wanted || (call.number != read && call.number != write) {
            return Ok(());
        }
        // No call moves more bytes than it was asked to.
        let len = (result as u64).min(call.args[2]) as usize;
        let bytes = self.kernel.read_memory(id, call.args[1], len);
        show.data(id, call.number == write, fd, bytes, out).map_err(Failure::Output)
    }
}

fn run(args: &[OsString], kernel: &mut dyn Kernel, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let mut fail = |message: &OsStr, more: &str| {
        let line = [NAME.as_bytes(), b": ", message.as_encoded_bytes(), b"\n", more.as_bytes()].concat();
        let _ = err.write_all(&line);
        1
    };
    let usage = format!("{TRY}\n");
    let parsed = match bu_opt::getopt_native(TABLE, args) {
        Ok(parsed) => parsed,
        Err(message) => return fail(&message, &usage),
    };
    let mut show = Show::default();
    let (mut follow, mut whole) = (false, false);
    for option in &parsed.options {
        match option.name {
            "eight-bit-clean" => show.raw = true,
            "no-headers" => show.no_headers = true,
            "follow" => follow = true,
            "tgid" => whole = true,
            "duplicates-removed" => show.no_duplicates = true,
            "help" => return u8::from(out.write_all(HELP.as_bytes()).is_err()),
            _ => return u8::from(writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION"))).is_err()),
        }
    }
    show.threads = whole;
    let Some((pid, descriptors)) = parsed.operands.split_first() else {
        return fail(OsStr::new("missing process ID"), &usage);
    };
    let number = |text: &OsStr, what: &str| {
        let number = bu_intarg::decimal(text, 0, i32::MAX.into());
        number.map(|n| n as i32).map_err(|bad| bu_intarg::message(&format!("invalid {what}"), text, bad))
    };
    let numbers = number(pid, "process ID")
        .and_then(|pid| Ok((pid, descriptors.iter().map(|fd| number(fd, "file descriptor")).collect::<Result<_, _>>()?)));
    let pid = match numbers {
        Ok((pid, descriptors)) => {
            show.descriptors = descriptors;
            pid
        }
        Err(message) => return fail(OsStr::new(&message), ""),
    };
    let mut tracer = Tracer { kernel, threads: BTreeMap::new() };
    let attached = tracer.attach_all(pid, whole, follow);
    if attached.is_err() {
        tracer.release();
    }
    let message = match attached.and_then(|()| tracer.watch(&mut show, out)) {
        Ok(()) => return 0,
        Err(Failure::Attach) => {
            let _ = writeln!(err, "Error attaching to pid {pid}");
            return 1;
        }
        Err(Failure::Follow(e)) => format!("cannot follow the children of {pid}: {}", bu_diag::file_error(&e)),
        Err(Failure::Output(e)) => format!("write error: {}", bu_diag::file_error(&e)),
    };
    fail(OsStr::new(&message), "")
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    run(&args, &mut System, &mut bu_sys::Stdout, &mut io::stderr().lock()).into()
}

#[cfg(test)]
mod tests;
