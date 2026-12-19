#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    unxz::main(std::env::args_os())
}
