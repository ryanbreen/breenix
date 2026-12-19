#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::process::ExitCode;

// Only Linux can flush one file system, and only the guest's help names its
// system.
#[cfg(target_os = "linux")]
const ALL_MOUNTS: &str = "those that hold each FILE";
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
const ALL_MOUNTS: &str = "all mounts";
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
const ALL_MOUNTS: &str = "all mounts on Breenix";

fn help() -> String {
    format!(
        "Usage: sync [OPTION]... [FILE]...
Flush pending writes for each FILE, or all storage with no FILE.
  -d, --data          Flush file data and essential metadata
  -f, --file-system   Flush filesystems ({ALL_MOUNTS})
      --help       Show usage
      --version    Show the release
"
    )
}

const OPTIONS: &[Spec] = &[
    Spec::new("data", Some('d'), Arg::Flag),
    Spec::new("file-system", Some('f'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("sync");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(parsed) => parsed,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for option in &parsed.options {
        match option.name {
            "help" => return diag.report_help(&help(), 0),
            "version" => return diag.report_version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    let operands = parsed.operands;
    use std::os::{fd::AsFd, unix::fs::OpenOptionsExt};
    let data = parsed.options.iter().any(|o| o.name == "data");
    let filesystem = parsed.options.iter().any(|o| o.name == "file-system");
    if data && filesystem {
        return diag.error("cannot specify both --data and --file-system", 1);
    }
    if data && operands.is_empty() {
        return diag.error("--data needs at least one argument", 1);
    }
    if operands.is_empty() {
        bu_sys::sync_storage();
        return ExitCode::SUCCESS;
    }
    let mut status = ExitCode::SUCCESS;
    const O_NONBLOCK: i32 = bu_sys::OpenFlags::NONBLOCK as i32;
    for path in operands {
        let open = |read| {
            std::fs::OpenOptions::new()
                .read(read)
                .write(!read)
                .custom_flags(O_NONBLOCK)
                .open(path)
        };
        let result = match open(true).or_else(|first| open(false).map_err(|_| first)) {
            Ok(file) => (if filesystem {
                // On a system without syncfs(2) this is sync(2), as in GNU.
                bu_sys::sync_filesystem(file.as_fd())
            } else if data {
                file.sync_data()
            } else {
                file.sync_all()
            })
            .map_err(|e| ("error syncing", e)),
            Err(e) => Err(("error opening", e)),
        };
        if let Err((what, e)) = result {
            let quoted = bu_quote::diagnostic(path);
            status = diag.error(format!("{what} {quoted}: {}", bu_diag::file_error(&e)), 1);
        }
    }
    status
}
