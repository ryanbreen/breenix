//! pslog(1). Inspect descriptor links without opening their targets.
#![forbid(unsafe_code)]
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

fn logs(w: &mut impl Write, p: &bu_proc::Proc, id: u32) -> io::Result<()> {
    let links = p.fd(id)?;
    writeln!(w, "Pid no {id}:")?;
    for path in links.values() {
        let bytes = path.as_os_str().as_encoded_bytes();
        if bytes.ends_with(b".log") {
            w.write_all(b"Log path: ")?;
            w.write_all(bytes)?;
            writeln!(w)?;
        }
    }
    Ok(())
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    // Only a test build (feature `fixture-root`) reads a recorded tree.
    #[cfg(feature = "fixture-root")]
    let p = bu_proc::Proc::new(std::env::var_os("BREENIX_SYSROOT").unwrap_or_else(|| "/".into()));
    #[cfg(not(feature = "fixture-root"))]
    let p = bu_proc::Proc::new("/");
    let mut any = false;
    for a in argv.skip(1) {
        match a.as_encoded_bytes() {
            b"--version" | b"-V" => {
                println!(
                    "{}",
                    bu_diag::version_line("pslog", env!("CARGO_PKG_VERSION"))
                );
                return ExitCode::SUCCESS;
            }
            b"--help" | b"-h" => {
                println!("Usage: pslog PID...\nList open log paths for each process.");
                return ExitCode::SUCCESS;
            }
            _ => (),
        }
        let Some(id) = a.to_str().and_then(|v| v.parse::<u32>().ok()) else {
            eprintln!("pslog: invalid process ID");
            return ExitCode::FAILURE;
        };
        any = true;
        if let Err(e) = logs(&mut io::stdout().lock(), &p, id) {
            if e.kind() == io::ErrorKind::NotFound {
                eprintln!("opendir: No such file or directory")
            } else {
                eprintln!("opendir: {e}")
            }
            return ExitCode::FAILURE;
        }
    }
    if !any {
        eprintln!("Usage: pslog PID...");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
