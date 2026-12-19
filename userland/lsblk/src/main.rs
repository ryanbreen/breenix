#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lsblk::main(std::env::args_os())
}
