#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    chcpu::main(std::env::args_os())
}
