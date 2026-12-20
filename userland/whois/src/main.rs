#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    whois::main(std::env::args_os())
}
