#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    resize::main(std::env::args_os())
}
