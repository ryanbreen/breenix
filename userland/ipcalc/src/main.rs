#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ipcalc::main(std::env::args_os())
}
