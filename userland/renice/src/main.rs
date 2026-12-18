#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    renice::main(std::env::args_os())
}
