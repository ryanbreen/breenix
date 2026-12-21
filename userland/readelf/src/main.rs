#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    readelf::main(std::env::args_os())
}
