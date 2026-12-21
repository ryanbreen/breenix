#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    setkeycodes::main(std::env::args_os())
}
