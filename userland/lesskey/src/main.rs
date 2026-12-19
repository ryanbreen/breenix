#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lesskey::main(std::env::args_os())
}
