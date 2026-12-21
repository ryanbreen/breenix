#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    cfdisk::main(std::env::args_os())
}
