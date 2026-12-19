#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    getty::main(std::env::args_os())
}
