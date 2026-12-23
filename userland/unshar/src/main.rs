#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    unshar::main(std::env::args_os())
}
