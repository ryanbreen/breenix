#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    usermod::main(std::env::args_os())
}
