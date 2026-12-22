#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    mapscrn::main(std::env::args_os())
}
