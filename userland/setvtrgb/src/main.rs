#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    setvtrgb::main(std::env::args_os())
}
