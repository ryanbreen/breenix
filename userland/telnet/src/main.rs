#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    telnet::main(std::env::args_os())
}
