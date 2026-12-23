#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    nameif::main(std::env::args_os())
}
