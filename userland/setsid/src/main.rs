#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    setsid::main(std::env::args_os())
}
