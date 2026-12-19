#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    e2fsck::main(std::env::args_os())
}
