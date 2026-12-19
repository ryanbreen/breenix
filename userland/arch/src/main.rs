#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    arch::main(std::env::args_os())
}
