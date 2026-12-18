#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    find::main(std::env::args_os())
}
