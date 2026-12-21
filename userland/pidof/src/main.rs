#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    pidof::main(std::env::args_os())
}
