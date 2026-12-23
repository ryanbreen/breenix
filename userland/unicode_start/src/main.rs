#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    unicode_start::main(std::env::args_os())
}
