#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    snice::main(std::env::args_os())
}
