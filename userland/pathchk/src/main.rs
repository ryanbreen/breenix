#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    pathchk::main(std::env::args_os())
}
