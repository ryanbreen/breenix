#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    fsck_msdos::main(std::env::args_os())
}
