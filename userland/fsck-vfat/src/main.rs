#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    fsck_vfat::main(std::env::args_os())
}
