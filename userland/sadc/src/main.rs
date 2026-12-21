#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    sadc::main(std::env::args_os())
}
