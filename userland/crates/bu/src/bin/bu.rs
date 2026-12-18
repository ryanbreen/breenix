use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut argv = std::env::args_os().peekable();
    let Some(path) = argv.peek() else {
        return usage();
    };
    let name = Path::new(path).file_name().unwrap_or(path);
    // Leave the invoked name at argv[0] in both forms, including for awk.
    let name = if name == "bu" {
        argv.next();
        let Some(command) = argv.peek() else {
            return usage();
        };
        command.as_os_str()
    } else {
        name
    };
    match name.as_bytes() {
        b"awk" => gawk::run_with_args(argv),
        b"cp" => cp::run_with_args("cp", argv),
        b"find" => find::main(argv),
        b"grep" => grep::run_with_args("grep", argv),
        b"gzip" => gzip::run_with_args("gzip", argv),
        b"less" => bu_pager::run_with_args(bu_pager::Mode::Less, argv),
        b"ls" => ls::run_with_args("ls", argv),
        b"sed" => sed::main(argv),
        b"stty" => stty::main(argv),
        b"tar" => bu_archive::run_with_args(true, argv),
        b"vi" => vi::run_with_args("vi", argv),
        b"xz" => xz::run_with_args("xz", argv),
        unknown => {
            let _ = io::stderr().write_all(&[b"bu: unknown command: ", unknown, b"\n"].concat());
            ExitCode::from(127)
        }
    }
}

fn usage() -> ExitCode {
    let _ = io::stderr().write_all(b"Usage: bu COMMAND [ARG...]\n");
    ExitCode::from(2)
}
