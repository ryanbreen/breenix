#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    users::main(std::env::args_os())
}
