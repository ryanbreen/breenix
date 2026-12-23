#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ipmaddr::main(std::env::args_os())
}
