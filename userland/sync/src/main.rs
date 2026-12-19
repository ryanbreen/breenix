#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    sync::main(std::env::args_os())
}
