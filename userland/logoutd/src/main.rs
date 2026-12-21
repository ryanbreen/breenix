#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    logoutd::main(std::env::args_os())
}
