#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    top::main(std::env::args_os())
}
