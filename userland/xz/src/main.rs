#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    xz::main(std::env::args_os())
}
