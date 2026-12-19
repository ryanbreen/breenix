#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    patch::main(std::env::args_os())
}
