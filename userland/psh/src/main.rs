#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    psh::main(std::env::args_os())
}
