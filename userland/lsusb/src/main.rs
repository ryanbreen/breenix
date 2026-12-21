#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lsusb::main(std::env::args_os())
}
