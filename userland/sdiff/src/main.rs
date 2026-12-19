#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    sdiff::main(std::env::args_os())
}
