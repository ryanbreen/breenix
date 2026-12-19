#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    fincore::main(std::env::args_os())
}
