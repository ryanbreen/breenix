#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    mkfs::main(std::env::args_os())
}
