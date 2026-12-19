#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    cp::main(std::env::args_os())
}
