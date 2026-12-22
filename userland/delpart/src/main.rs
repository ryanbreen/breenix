#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    delpart::main(std::env::args_os())
}
