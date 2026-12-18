#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    tee::main(std::env::args_os())
}
