#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    rdate::main(std::env::args_os())
}
