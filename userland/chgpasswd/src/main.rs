#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    chgpasswd::main(std::env::args_os())
}
