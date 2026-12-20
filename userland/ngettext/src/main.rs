#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ngettext::main(std::env::args_os())
}
