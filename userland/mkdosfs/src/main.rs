#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    mkdosfs::main(std::env::args_os())
}
