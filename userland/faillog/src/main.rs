#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    faillog::main(std::env::args_os())
}
