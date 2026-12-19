#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    dircolors::main(std::env::args_os())
}
