#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    getkeycodes::main(std::env::args_os())
}
