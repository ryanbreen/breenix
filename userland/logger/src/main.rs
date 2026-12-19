#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    logger::main(std::env::args_os())
}
