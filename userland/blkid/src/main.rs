#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    blkid::main(std::env::args_os())
}
