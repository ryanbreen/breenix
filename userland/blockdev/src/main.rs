#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    blockdev::main(std::env::args_os())
}
