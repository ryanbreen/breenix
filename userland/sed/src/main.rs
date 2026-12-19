#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    sed::main(std::env::args_os())
}
