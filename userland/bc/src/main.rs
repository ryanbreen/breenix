#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    bc::main(std::env::args_os())
}
