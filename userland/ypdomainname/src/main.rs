#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ypdomainname::main(std::env::args_os())
}
