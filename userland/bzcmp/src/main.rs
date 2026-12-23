#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    bzcmp::main(std::env::args_os())
}
