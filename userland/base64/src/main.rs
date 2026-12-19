#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    base64::main(std::env::args_os())
}
