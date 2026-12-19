#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    pv::main(std::env::args_os())
}
