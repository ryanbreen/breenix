#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    touch::main(std::env::args_os())
}
