#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    groupadd::main(std::env::args_os())
}
