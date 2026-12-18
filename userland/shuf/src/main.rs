#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    shuf::main(std::env::args_os())
}
