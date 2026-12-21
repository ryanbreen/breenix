#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    nm::main(std::env::args_os())
}
