#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    cat::main(std::env::args_os())
}
