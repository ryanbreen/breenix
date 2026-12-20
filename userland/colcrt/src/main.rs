#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    colcrt::main(std::env::args_os())
}
