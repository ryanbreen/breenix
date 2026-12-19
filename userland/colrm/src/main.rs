#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    colrm::main(std::env::args_os())
}
