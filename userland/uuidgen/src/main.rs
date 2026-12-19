#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    uuidgen::main(std::env::args_os())
}
