#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    bits::main(std::env::args_os())
}
