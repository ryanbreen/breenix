#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    namei::main(std::env::args_os())
}
