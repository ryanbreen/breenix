#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    zipsplit::main(std::env::args_os())
}
