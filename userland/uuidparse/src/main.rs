#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    uuidparse::main(std::env::args_os())
}
