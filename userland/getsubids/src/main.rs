#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    getsubids::main(std::env::args_os())
}
