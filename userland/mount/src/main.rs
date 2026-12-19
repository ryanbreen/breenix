#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    mount::main(std::env::args_os())
}
