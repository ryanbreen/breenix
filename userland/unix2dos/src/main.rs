#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    unix2dos::main(std::env::args_os())
}
