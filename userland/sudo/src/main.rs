#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    sudo::main(std::env::args_os())
}
