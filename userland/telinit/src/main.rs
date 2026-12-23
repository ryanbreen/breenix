#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    telinit::main(std::env::args_os())
}
