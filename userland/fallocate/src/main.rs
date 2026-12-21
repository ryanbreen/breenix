#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    fallocate::main(std::env::args_os())
}
