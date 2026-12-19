#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    rmdir::main(std::env::args_os())
}
