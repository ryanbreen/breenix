//! Every installed Wonderland command prints `NAME (Breenix Wonderland) VERSION`
//! as the first line of `NAME --version`, with the version from its own
//! manifest (DEV-556(3)). The test binary is its own multi-call program: it runs
//! each command's entry in a child process named after the command.
//!
//! The portable core runs on every host. macOS also checks system commands
//! that build without libbreenix or Linux-only dependencies.
//!
//! Breenix's tree adds its own programs to the workspace through its overlay,
//! userland/Cargo.breenix.toml. They are not Wonderland commands, and
//! Wonderland's workspace must resolve without them, so this test leaves them out.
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
// generate.py writes system! for a command that builds only for Linux and
// Breenix. Wonderland's table has no such row at this commit, so on macOS the
// macro can go unused until one returns.
#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
#[allow(unused_macros)]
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

const CHILD: &str = "BU_VERSIONS_COMMAND";
// POSIX makes test's arguments operands, so `test --version` is true and silent.
const NO_VERSION: &[&str] = &["test"];
// The bzip2 commands, debugfs, and dumpe2fs report versions on standard error.
const ON_STDERR: &[&str] = &["bunzip2", "bzcat", "bzip2", "debugfs", "dumpe2fs"];
// Short options whose reference manual gives them the same meaning.
const SHORT: &[(&str, &str)] = &[
    ("addr2line", "-V"),
    ("anacron", "-V"),
    ("bits", "-V"),
    ("c++filt", "-v"),
    ("cfdisk", "-V"),
    ("chfn", "-V"),
    ("chsh", "-V"),
    ("clear", "-V"),
    ("clockdiff", "-V"),
    ("cron", "-V"),
    ("crond", "-V"),
    ("cronnext", "-V"),
    ("cxxfilt", "-v"),
    ("debugfs", "-V"),
    ("domainname", "-V"),
    ("dosfslabel", "-V"),
    ("dumpe2fs", "-V"),
    ("elfedit", "-v"),
    ("fadvise", "-V"),
    ("fatlabel", "-V"),
    ("hardlink", "-V"),
    ("iconv", "-V"),
    ("ip", "-V"),
    ("ip", "-Version"),
    ("ipcmk", "-V"),
    ("isosize", "-V"),
    ("locale", "-V"),
    ("localedef", "-V"),
    ("logrotate", "-V"),
    ("lsclocks", "-V"),
    ("netstat", "-V"),
    ("nisdomainname", "-V"),
    ("nm", "-V"),
    ("objcopy", "-V"),
    ("objdump", "-V"),
    ("prlimit", "-V"),
    ("ps", "-V"),
    ("ranlib", "-V"),
    ("ranlib", "-v"),
    ("readelf", "-v"),
    ("red", "-V"),
    ("reset", "-V"),
    ("resize", "-v"),
    ("route", "-V"),
    ("setfont", "-V"),
    ("setpgid", "-V"),
    ("size", "-V"),
    ("size", "-v"),
    ("socat", "-V"),
    ("ss", "-V"),
    ("strip", "-V"),
    ("switch_root", "-V"),
    ("tracepath", "-V"),
    ("ypdomainname", "-V"),
];

fn userland() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

/// The members of a manifest's one-line `members = [...]`, if it has one.
fn members(manifest: &str) -> Option<Vec<&str>> {
    let list = manifest
        .lines()
        .find_map(|line| line.strip_prefix("members = ["))?;
    Some(list.split('"').skip(1).step_by(2).collect())
}

/// The names the image installs: each Wonderland command package, `[` for
/// bracket, and bu's public names without a package, such as mkfs.ext2 and
/// mklost+found. Breenix's overlay members are Breenix's own, and Wonderland's
/// tree has no overlay.
fn installed() -> Vec<String> {
    let manifest = std::fs::read_to_string(userland().join("Cargo.toml")).unwrap();
    let overlay =
        std::fs::read_to_string(userland().join("Cargo.breenix.toml")).unwrap_or_default();
    let breenix = members(&overlay).unwrap_or_default();
    let mut names = vec!["[".to_owned()];
    names.extend(PUBLIC.iter().map(|name| name.to_string()));
    for member in members(&manifest).expect("workspace members") {
        if member.contains('/') || member == "bracket" || breenix.contains(&member) {
            continue;
        }
        names.push(member.to_owned());
    }
    names.sort();
    names
}

fn release(package: &str) -> String {
    let manifest = userland().join(package).join("Cargo.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    text.lines()
        .find_map(|line| line.strip_prefix("version = \"")?.strip_suffix('"'))
        .map(str::to_owned)
        .unwrap_or_else(|| panic!("no version in {}", manifest.display()))
}

fn main() -> ExitCode {
    if let Some(name) = std::env::var_os(CHILD) {
        let row = COMMANDS.iter().find(|row| name == row.0);
        let entry = row
            .and_then(|row| row.2)
            .expect("command built on this host");
        return entry(std::env::args_os().collect::<Vec<_>>().into_iter());
    }
    let installed = installed();
    let unlisted: Vec<_> = installed
        .iter()
        .filter(|name| !COMMANDS.iter().any(|row| row.0 == *name))
        .collect();
    let extra: Vec<_> = COMMANDS
        .iter()
        .filter(|row| !installed.iter().any(|name| row.0 == name))
        .map(|row| row.0)
        .collect();
    assert!(
        unlisted.is_empty() && extra.is_empty(),
        "run crates/bu-versions/generate.py: installed but not in the table {unlisted:?}, in the table but not installed {extra:?}"
    );
    let exe = std::env::current_exe().unwrap();
    let (mut checked, mut absent, mut wrong) = (0, Vec::new(), Vec::new());
    for &(name, package, entry) in COMMANDS {
        if NO_VERSION.contains(&name) {
            continue;
        }
        if entry.is_none() {
            absent.push(name);
            continue;
        }
        let want = format!("{name} (Breenix Wonderland) {}", release(package));
        let short = SHORT.iter().filter(|s| s.0 == name).map(|s| s.1);
        for option in std::iter::once("--version").chain(short) {
            let out = Command::new(&exe)
                .arg0(name)
                .arg(option)
                .env(CHILD, name)
                .stdin(Stdio::null())
                .output()
                .unwrap();
            let text = if ON_STDERR.contains(&name) {
                &out.stderr
            } else {
                &out.stdout
            };
            let first = text.split(|&b| b == b'\n').next().unwrap_or_default();
            if first != want.as_bytes() {
                wrong.push(format!(
                    "{name} {option}: {:?} (status {:?}, stderr {:?})",
                    String::from_utf8_lossy(first),
                    out.status.code(),
                    String::from_utf8_lossy(&out.stderr),
                ));
            }
        }
        checked += 1;
    }
    println!(
        "version: {checked} commands checked, {} not built on this host, {} outside the format",
        absent.len(),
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
