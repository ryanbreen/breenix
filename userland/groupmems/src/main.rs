#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    groupmems::main(std::env::args_os())
}
