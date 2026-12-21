#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    dmesg::main(std::env::args_os())
}
