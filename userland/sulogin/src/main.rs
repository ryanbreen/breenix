#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    sulogin::main(std::env::args_os())
}
