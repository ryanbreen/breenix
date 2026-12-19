#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    groupmod::main(std::env::args_os())
}
