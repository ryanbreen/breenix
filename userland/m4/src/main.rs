#![forbid(unsafe_code)]

fn main() -> std::process::ExitCode {
    m4::main(std::env::args_os())
}
