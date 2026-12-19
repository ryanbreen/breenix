#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    mkfs_minix::main(std::env::args_os())
}
