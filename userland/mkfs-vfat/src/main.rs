#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    mkfs_vfat::main(std::env::args_os())
}
