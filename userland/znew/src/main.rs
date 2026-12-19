#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    znew::main(std::env::args_os())
}
