#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    klogd::main(std::env::args_os())
}
