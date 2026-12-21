#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    socat::main(std::env::args_os())
}
