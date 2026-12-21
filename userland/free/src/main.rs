#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    free::main(std::env::args_os())
}
