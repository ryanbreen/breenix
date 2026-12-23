#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    psfstriptable::main(std::env::args_os())
}
