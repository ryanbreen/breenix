#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    sa::main(std::env::args_os())
}
