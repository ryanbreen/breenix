#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ls::main(std::env::args_os())
}
