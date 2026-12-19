#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    uname::main(std::env::args_os())
}
