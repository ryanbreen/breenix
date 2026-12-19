#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    fsck::main(std::env::args_os())
}
