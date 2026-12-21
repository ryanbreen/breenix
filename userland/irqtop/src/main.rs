#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    irqtop::main(std::env::args_os())
}
