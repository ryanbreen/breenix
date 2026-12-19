#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ifconfig::main(std::env::args_os())
}
