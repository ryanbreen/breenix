#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    fsck_ext2::main(std::env::args_os())
}
