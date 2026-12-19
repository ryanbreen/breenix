#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    dirname::main(std::env::args_os())
}
