#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    mkfs_msdos::main(std::env::args_os())
}
