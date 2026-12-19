#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    mkpasswd::main(std::env::args_os())
}
