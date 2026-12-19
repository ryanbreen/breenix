#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    gpasswd::main(std::env::args_os())
}
