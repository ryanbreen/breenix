#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    comm::main(std::env::args_os())
}
