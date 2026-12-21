#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    loadkeys::main(std::env::args_os())
}
