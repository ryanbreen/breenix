#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    debugfs::main(std::env::args_os())
}
