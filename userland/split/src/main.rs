#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    split::main(std::env::args_os())
}
