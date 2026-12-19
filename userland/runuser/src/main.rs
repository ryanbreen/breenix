#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    runuser::main(std::env::args_os())
}
