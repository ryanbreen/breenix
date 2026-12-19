#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    zmore::main(std::env::args_os())
}
