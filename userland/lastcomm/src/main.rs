#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lastcomm::main(std::env::args_os())
}
