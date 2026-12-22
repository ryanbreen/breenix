#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    exch::main(std::env::args_os())
}
