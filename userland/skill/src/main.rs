#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    skill::main(std::env::args_os())
}
