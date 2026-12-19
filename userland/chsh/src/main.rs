#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    chsh::main(std::env::args_os())
}
