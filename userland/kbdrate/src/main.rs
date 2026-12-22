#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    kbdrate::main(std::env::args_os())
}
