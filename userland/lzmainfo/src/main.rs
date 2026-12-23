#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lzmainfo::main(std::env::args_os())
}
