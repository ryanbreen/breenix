#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    printenv::main(std::env::args_os())
}
