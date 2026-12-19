#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    less::main(std::env::args_os())
}
