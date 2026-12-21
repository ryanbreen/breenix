#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    killall5::main(std::env::args_os())
}
