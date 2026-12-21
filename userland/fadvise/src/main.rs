#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    fadvise::main(std::env::args_os())
}
