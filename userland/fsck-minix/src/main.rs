#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    fsck_minix::main(std::env::args_os())
}
