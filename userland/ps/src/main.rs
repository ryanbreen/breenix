#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ps::main(std::env::args_os())
}
