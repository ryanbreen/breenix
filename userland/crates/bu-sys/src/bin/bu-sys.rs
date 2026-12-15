//! On-box probes. The alias child reports the actual argv supplied by exec.
#![forbid(unsafe_code)]
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::{fs::symlink, process::CommandExt};
use std::process::Command;

fn main() -> io::Result<()> {
    let mut args = std::env::args_os();
    let program = args.next().unwrap();
    match args.next().unwrap().to_str().unwrap() {
        "exec" => {
            symlink(program, "alias")?;
            Err(Command::new("./alias").arg("child").exec())
        }
        "child" => writeln!(io::stdout(), "{}", program.to_string_lossy()),
        "tty" => {
            let input = io::stdin();
            assert!(!bu_sys::isatty(input.as_fd()));
            assert!(bu_sys::tcgetattr(input.as_fd()).is_err());
            Ok(())
        }
        "pipe" => {
            let (read, mut write) = io::pipe()?;
            drop(read);
            bu_sys::default_sigpipe()?;
            write.write_all(b"x")
        }
        _ => unreachable!(),
    }
}
