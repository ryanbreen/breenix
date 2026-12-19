#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    look::main(std::env::args_os())
}
