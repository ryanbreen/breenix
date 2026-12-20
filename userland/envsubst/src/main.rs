#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    envsubst::main(std::env::args_os())
}
