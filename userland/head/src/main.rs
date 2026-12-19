#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    head::main(std::env::args_os())
}
