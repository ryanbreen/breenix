#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    losetup::main(std::env::args_os())
}
