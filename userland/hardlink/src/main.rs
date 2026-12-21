#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    hardlink::main(std::env::args_os())
}
