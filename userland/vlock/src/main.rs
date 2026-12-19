#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    vlock::main(std::env::args_os())
}
