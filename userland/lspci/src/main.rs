#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lspci::main(std::env::args_os())
}
