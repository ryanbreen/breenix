#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    tabs::main(std::env::args_os())
}
