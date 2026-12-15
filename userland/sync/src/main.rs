use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_quote::Style;
use std::process::ExitCode;

const HELP: &str = "Usage: sync [OPTION]... [FILE]...
Flush pending writes for each FILE, or all storage with no FILE.
  -d, --data          Flush file data and essential metadata
  -f, --file-system   Flush filesystems (all mounts on Breenix)
      --help       Show usage
      --version    Show the release
";

const OPTIONS: &[Spec] = &[
    Spec::new("data", Some('d'), Arg::Flag),
    Spec::new("file-system", Some('f'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

fn main() -> ExitCode {
    let diag = Diagnostics("sync");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(parsed) => parsed,
        Err(e) => return diag.usage(e, 1),
    };
    for option in &parsed.options {
        match option.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    let operands = parsed.operands;
    use std::os::unix::fs::OpenOptionsExt;
    let data = parsed.options.iter().any(|o| o.name == "data");
    let filesystem = parsed.options.iter().any(|o| o.name == "file-system");
    if data && filesystem {
        return diag.error("cannot specify both --data and --file-system", 1);
    }
    if data && operands.is_empty() {
        return diag.error("--data needs at least one argument", 1);
    }
    // Like GNU on a system without syncfs, flush all mounts for -f.
    if filesystem || operands.is_empty() {
        bu_sys::sync_storage();
        return ExitCode::SUCCESS;
    }
    let mut status = ExitCode::SUCCESS;
    const O_NONBLOCK: i32 = 0x800;
    for path in operands {
        let open = |read| {
            std::fs::OpenOptions::new()
                .read(read)
                .write(!read)
                .custom_flags(O_NONBLOCK)
                .open(path)
        };
        let result = match open(true).or_else(|first| open(false).map_err(|_| first)) {
            Ok(file) => (if data {
                file.sync_data()
            } else {
                file.sync_all()
            })
            .map_err(|e| ("error syncing", e)),
            Err(e) => Err(("error opening", e)),
        };
        if let Err((what, e)) = result {
            let quoted = Style::ShellAlways.quote(&path.to_string_lossy());
            let message = e.to_string();
            status = diag.error(
                format!(
                    "{what} {quoted}: {}",
                    message.split(" (os error").next().unwrap()
                ),
                1,
            );
        }
    }
    status
}
