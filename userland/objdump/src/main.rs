#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    objdump::main(std::env::args_os())
}
