#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    kill::main(std::env::args_os())
}
