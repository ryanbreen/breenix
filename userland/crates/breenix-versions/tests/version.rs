//! Each of Breenix's own programs prints `NAME (Breenix Wonderland) VERSION` as
//! the first line of `NAME --version`, with the version from its own manifest.
//! Wonderland's crates/bu-versions checks the Wonderland commands and leaves
//! these out, because Wonderland's workspace does not have them (DEV-600(3)(d)).
//! The test binary is its own multi-call program: it runs each program's entry
//! in a child process named after the program.
//!
//! bsshd forks through libbreenix, whose fork needs the guest's libc, so no
//! host builds it here; its version is checked on the box.
use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

type Entry = fn(std::vec::IntoIter<OsString>) -> ExitCode;
// Installed name, package directory, and the entry where this host builds it.
type Row = (&'static str, &'static str, Option<Entry>);

macro_rules! portable {
    ($entry:path) => {
        Some($entry as Entry)
    };
}
#[cfg(any(target_os = "linux", target_os = "breenix"))]
use portable as system;
#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
macro_rules! system {
    ($entry:path) => {
        None
    };
}
#[cfg(target_os = "macos")]
use portable as native;
#[cfg(not(target_os = "macos"))]
use system as native;
include!("version/table.rs");

const CHILD: &str = "BREENIX_VERSIONS_COMMAND";

fn release(package: &str) -> String {
    let manifest = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .join(package)
        .join("Cargo.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    text.lines()
        .find_map(|line| line.strip_prefix("version = \"")?.strip_suffix('"'))
        .map(str::to_owned)
        .unwrap_or_else(|| panic!("no version in {}", manifest.display()))
}

fn main() -> ExitCode {
    if let Some(name) = std::env::var_os(CHILD) {
        let entry = COMMANDS
            .iter()
            .find(|row| name == row.0)
            .and_then(|row| row.2)
            .expect("program built on this host");
        return entry(std::env::args_os().collect::<Vec<_>>().into_iter());
    }
    let exe = std::env::current_exe().unwrap();
    let (mut checked, mut absent, mut wrong) = (0, 0, Vec::new());
    for &(name, package, entry) in COMMANDS {
        if entry.is_none() {
            absent += 1;
            continue;
        }
        let want = format!("{name} (Breenix Wonderland) {}", release(package));
        let out = Command::new(&exe)
            .arg0(name)
            .arg("--version")
            .env(CHILD, name)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let first = out.stdout.split(|&b| b == b'\n').next().unwrap_or_default();
        if first != want.as_bytes() {
            wrong.push(format!(
                "{name} --version: {:?} (status {:?}, stderr {:?})",
                String::from_utf8_lossy(first),
                out.status.code(),
                String::from_utf8_lossy(&out.stderr),
            ));
        }
        checked += 1;
    }
    println!(
        "version: {checked} Breenix programs checked, {absent} not built on this host, {} outside the format",
        wrong.len()
    );
    for line in &wrong {
        println!("  {line}");
    }
    if wrong.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
