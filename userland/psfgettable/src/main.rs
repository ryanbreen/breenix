#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    psfgettable::main(std::env::args_os())
}
