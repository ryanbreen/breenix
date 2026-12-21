#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    sshd::main(std::env::args_os())
}
