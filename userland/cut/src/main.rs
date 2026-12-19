#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    cut::main(std::env::args_os())
}
