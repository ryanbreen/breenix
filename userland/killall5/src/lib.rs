//! System V killall5(8). Read one proc_pid_stat(5) record at a time.
#![forbid(unsafe_code)]
use bu_proc::Proc;
use std::{
    collections::BTreeSet,
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};
#[cfg(test)]
mod tests;

struct Options {
    signal: i32,
    omit: BTreeSet<u32>,
}
impl Options {
    fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Self, ()> {
        let mut opts = Self {
            signal: 9,
            omit: BTreeSet::new(),
        };
        let mut explicit = false;
        while let Some(arg) = args.next() {
            let text = arg.to_str().ok_or(())?;
            if text == "-o" {
                let pids = args.next().ok_or(())?;
                for pid in pids.to_str().ok_or(())?.split(',') {
                    opts.omit.insert(pid.parse().map_err(|_| ())?);
                }
            } else {
                if explicit {
                    return Err(());
                }
                explicit = true;
                opts.signal = text.strip_prefix('-').ok_or(())?.parse().map_err(|_| ())?;
                if !(0..=64).contains(&opts.signal) {
                    return Err(());
                }
            }
        }
        Ok(opts)
    }
    fn send(
        &self,
        procfs: &Proc,
        caller: u32,
        mut signal: impl FnMut(i32, i32) -> io::Result<()>,
    ) -> io::Result<u8> {
        let session = procfs
            .stat(caller)?
            .field(6)
            .ok_or(io::ErrorKind::InvalidData)?;
        let mut status = 2;
        for entry in std::fs::read_dir(procfs.procfs())? {
            let Some(pid) = entry?
                .file_name()
                .to_str()
                .and_then(|s| s.parse::<u32>().ok())
            else {
                continue;
            };
            if pid <= 1 || pid == caller || pid > i32::MAX as u32 || self.omit.contains(&pid) {
                continue;
            }
            let row = match procfs.stat(pid) {
                Ok(row) => row,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                    ) =>
                {
                    continue
                }
                Err(e) => return Err(e),
            };
            // Field 9 includes PF_KTHREAD on Linux. Breenix exposes only
            // user processes in these directories.
            if row.pid != pid
                || row.field(6) == Some(session)
                || row.state == b'Z'
                || row.field(9).is_none_or(|flags| flags & 0x0020_0000 != 0)
            {
                continue;
            }
            if signal(pid as i32, self.signal).is_ok() {
                status = 0
            }
        }
        Ok(status)
    }
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let mut args = argv.skip(1).peekable();
    if args.peek().is_some_and(|a| a == "--help") {
        return bu_sys::finish("killall5",writeln!(io::stdout(),"Usage: killall5 [-SIGNAL] [-o PID[,PID...]]...\nSignal user processes outside this session except init and the listed PIDs."));
    }
    if args.peek().is_some_and(|a| a == "--version") {
        return bu_sys::finish(
            "killall5",
            bu_diag::print_version("killall5", env!("CARGO_PKG_VERSION")),
        );
    }
    let Ok(options) = Options::parse(args) else {
        return ExitCode::FAILURE;
    };
    match options.send(&Proc::new("/"), std::process::id(), bu_sys::process::kill) {
        Ok(code) => ExitCode::from(code),
        Err(e) => bu_sys::finish("killall5", Err(e)),
    }
}
