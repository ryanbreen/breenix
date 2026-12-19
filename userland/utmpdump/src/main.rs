#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    utmpdump::main(std::env::args_os())
}
