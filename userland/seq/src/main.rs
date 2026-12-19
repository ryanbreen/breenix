#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    seq::main(std::env::args_os())
}
