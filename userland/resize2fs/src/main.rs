#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    resize2fs::main(std::env::args_os())
}
