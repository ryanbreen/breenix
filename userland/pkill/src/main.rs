#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    pkill::main(std::env::args_os())
}
