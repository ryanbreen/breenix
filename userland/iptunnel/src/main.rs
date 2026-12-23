#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    iptunnel::main(std::env::args_os())
}
