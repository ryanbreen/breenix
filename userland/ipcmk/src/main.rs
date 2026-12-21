#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ipcmk::main(std::env::args_os())
}
