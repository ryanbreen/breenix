#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    groupdel::main(std::env::args_os())
}
