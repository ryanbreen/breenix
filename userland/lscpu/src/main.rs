#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lscpu::main(std::env::args_os())
}
