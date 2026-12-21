#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    openvt::main(std::env::args_os())
}
