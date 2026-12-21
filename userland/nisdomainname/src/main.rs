#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    nisdomainname::main(std::env::args_os())
}
