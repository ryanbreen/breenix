#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    findfs::main(std::env::args_os())
}
