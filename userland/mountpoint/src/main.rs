#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    mountpoint::main(std::env::args_os())
}
