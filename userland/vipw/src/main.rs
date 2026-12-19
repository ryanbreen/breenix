#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    vipw::main(std::env::args_os())
}
