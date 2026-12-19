#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    mcookie::main(std::env::args_os())
}
