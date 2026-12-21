#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    fbset::main(std::env::args_os())
}
