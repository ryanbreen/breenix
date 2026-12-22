#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    fstrim::main(std::env::args_os())
}
