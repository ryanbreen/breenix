#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    umount::main(std::env::args_os())
}
