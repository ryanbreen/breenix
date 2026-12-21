#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    sar::main(std::env::args_os())
}
