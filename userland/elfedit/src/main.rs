#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    elfedit::main(std::env::args_os())
}
