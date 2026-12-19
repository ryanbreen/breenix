#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lzcat::main(std::env::args_os())
}
