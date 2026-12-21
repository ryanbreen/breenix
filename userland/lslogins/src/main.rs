#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lslogins::main(std::env::args_os())
}
