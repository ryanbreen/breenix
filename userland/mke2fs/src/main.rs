#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    mke2fs::main(std::env::args_os())
}
