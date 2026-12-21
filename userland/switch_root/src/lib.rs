//! switch_root(8).
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use std::ffi::OsStr;
use std::{ffi::OsString, process::ExitCode};
const NAME: &str = "switch_root";
fn fail(msg: impl AsRef<std::ffi::OsStr>) -> ! {
    bu_run::fail(NAME, msg, 1)
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let p = bu_opt::parse_native(
        &[
            Spec::new("help", Some('h'), Flag),
            Spec::new("version", Some('V'), Flag),
        ],
        &args,
        true,
        |_| false,
    )
    .unwrap_or_else(|mut e| {
        e.push(format!("\nTry '{NAME} --help' for more information."));
        fail(e)
    });
    for o in &p.options {
        match o.name {
            "help" => {
                println!("Usage: switch_root NEWROOT INIT [ARG]...\nFor initial boot only.\nMove the mounted proc, dev, sys, and run trees under NEWROOT, move that mount over the old root, change root, and execute INIT.\nThis implementation leaves the old root contents intact.\nA handoff can leave mounts moved even if INIT fails.\n-h,--help\n-V,--version");
                return ExitCode::SUCCESS;
            }
            "version" => {
                println!("{NAME} {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            _ => (),
        }
    }
    let [root, command @ ..] = p.operands.as_slice() else {
        usage()
    };
    if command.is_empty() {
        usage()
    }
    handoff(root, command).unwrap_or_else(|e| fail(bu_run::file_error(&e)));
    ExitCode::FAILURE
}
fn usage() -> ! {
    fail("not enough arguments\nTry 'switch_root --help' for more information.")
}
#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
fn handoff(_: &OsStr, _: &[&OsStr]) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}
#[cfg(any(target_os = "linux", target_os = "breenix"))]
fn handoff(root: &OsStr, command: &[&OsStr]) -> std::io::Result<()> {
    use std::{env, fs, path::Path};
    let root = fs::canonicalize(root)?;
    let mounts = bu_sys::mounts()?;
    let mounted = |p: &Path| mounts.iter().any(|m| m.target == p.as_os_str());
    if root == Path::new("/") || !mounted(&root) || !root.is_dir() {
        fail("new root must be a separate mount point")
    }
    let mut moves = Vec::new();
    for name in ["dev", "proc", "sys", "run"] {
        let from = Path::new("/").join(name);
        if !mounted(&from) {
            continue;
        }
        let to = root.join(name);
        if root.starts_with(&from) || !fs::symlink_metadata(&to)?.is_dir() || mounted(&to) {
            fail("unsafe mount destination")
        }
        moves.push((from, to))
    }
    let move_mount = |a: &Path, b: &Path| {
        bu_sys::disk::attach(
            a.as_os_str(),
            b.as_os_str(),
            OsStr::new(""),
            8192,
            OsStr::new(""),
        )
    };
    env::set_current_dir(&root)?;
    let mut moved = Vec::new();
    for (from, to) in moves
        .iter()
        .map(|(a, b)| (a.as_path(), b.as_path()))
        .chain([(Path::new("."), Path::new("/"))])
    {
        if let Err(e) = move_mount(from, to) {
            for (src, dst) in moved.into_iter().rev() {
                move_mount(dst, src)?
            }
            return Err(e);
        }
        moved.push((from, to));
    }
    bu_sys::process::chroot(c".")?;
    env::set_current_dir("/")?;
    bu_run::exec(NAME, bu_run::command(NAME, command))
}
