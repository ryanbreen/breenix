#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ifdown::main(std::env::args_os())
}
