#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    readlink::main(std::env::args_os())
}
