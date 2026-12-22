#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    pipesz::main(std::env::args_os())
}
