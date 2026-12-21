#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    reboot::main(std::env::args_os())
}
