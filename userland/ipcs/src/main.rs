#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ipcs::main(std::env::args_os())
}
