#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    e2image::main(std::env::args_os())
}
