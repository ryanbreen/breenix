#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    showkey::main(std::env::args_os())
}
