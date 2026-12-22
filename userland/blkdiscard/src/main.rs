#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    blkdiscard::main(std::env::args_os())
}
