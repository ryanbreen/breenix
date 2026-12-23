#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    psfxtable::main(std::env::args_os())
}
