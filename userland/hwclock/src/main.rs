#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    hwclock::main(std::env::args_os())
}
