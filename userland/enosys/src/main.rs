#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    enosys::main(std::env::args_os())
}
