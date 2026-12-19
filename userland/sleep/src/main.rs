#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    sleep::main(std::env::args_os())
}
