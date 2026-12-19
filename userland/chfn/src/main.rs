#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    chfn::main(std::env::args_os())
}
