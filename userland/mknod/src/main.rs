#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    mknod::main(std::env::args_os())
}
