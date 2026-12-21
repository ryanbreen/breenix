#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    poweroff::main(std::env::args_os())
}
