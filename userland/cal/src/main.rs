#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    cal::main(std::env::args_os())
}
