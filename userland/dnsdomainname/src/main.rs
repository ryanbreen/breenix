#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    dnsdomainname::main(std::env::args_os())
}
