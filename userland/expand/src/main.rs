#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    expand::main(std::env::args_os())
}
