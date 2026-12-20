#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    infotocap::main(std::env::args_os())
}
