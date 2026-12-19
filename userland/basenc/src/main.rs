#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    basenc::main(std::env::args_os())
}
