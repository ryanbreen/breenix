#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    agetty::main(std::env::args_os())
}
