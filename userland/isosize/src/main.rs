#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    isosize::main(std::env::args_os())
}
