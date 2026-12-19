#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    login::main(std::env::args_os())
}
