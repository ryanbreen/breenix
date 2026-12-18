#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    link::main(std::env::args_os())
}
