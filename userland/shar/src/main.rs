#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    shar::main(std::env::args_os())
}
