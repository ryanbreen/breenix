#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    setpriv::main(std::env::args_os())
}
