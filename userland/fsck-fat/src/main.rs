#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    fsck_fat::main(std::env::args_os())
}
