#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lzma::main(std::env::args_os())
}
