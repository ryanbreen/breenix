#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    zforce::main(std::env::args_os())
}
