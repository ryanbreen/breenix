#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    scriptlive::main(std::env::args_os())
}
