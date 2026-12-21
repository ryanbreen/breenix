#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    domainname::main(std::env::args_os())
}
