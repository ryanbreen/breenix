#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lexgrog::main(std::env::args_os())
}
