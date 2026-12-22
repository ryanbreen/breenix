#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    filefrag::main(std::env::args_os())
}
