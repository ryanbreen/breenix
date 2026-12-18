#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    chmod::main(std::env::args_os())
}
