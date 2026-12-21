#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    fgconsole::main(std::env::args_os())
}
