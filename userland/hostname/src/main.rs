#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    hostname::main(std::env::args_os())
}
