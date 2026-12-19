#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    sfdisk::main(std::env::args_os())
}
