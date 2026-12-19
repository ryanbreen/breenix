#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    userdel::main(std::env::args_os())
}
