#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    objcopy::main(std::env::args_os())
}
