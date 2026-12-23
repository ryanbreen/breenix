#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    swapon::main(std::env::args_os())
}
