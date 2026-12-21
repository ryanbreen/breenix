#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lsof::main(std::env::args_os())
}
