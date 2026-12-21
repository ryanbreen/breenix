#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    tzselect::main(std::env::args_os())
}
