#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    view::main(std::env::args_os())
}
