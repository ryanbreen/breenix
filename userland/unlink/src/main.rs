#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    unlink::main(std::env::args_os())
}
