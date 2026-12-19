#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    zdiff::main(std::env::args_os())
}
