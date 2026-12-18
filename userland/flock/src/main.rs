#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    flock::main(std::env::args_os())
}
