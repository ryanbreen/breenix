#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    mkswap::main(std::env::args_os())
}
