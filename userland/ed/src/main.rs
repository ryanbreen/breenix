#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ed::main(std::env::args_os())
}
