#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    tune2fs::main(std::env::args_os())
}
