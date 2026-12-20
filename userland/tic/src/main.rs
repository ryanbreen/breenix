#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    tic::main(std::env::args_os())
}
