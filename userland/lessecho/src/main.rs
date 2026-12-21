#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lessecho::main(std::env::args_os())
}
