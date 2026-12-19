#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    hexdump::main(std::env::args_os())
}
