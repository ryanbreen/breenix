#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    pidwait::main(std::env::args_os())
}
