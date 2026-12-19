#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    nslookup::main(std::env::args_os())
}
