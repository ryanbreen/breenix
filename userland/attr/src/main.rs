#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    attr::main(std::env::args_os())
}
