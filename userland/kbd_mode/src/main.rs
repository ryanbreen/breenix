#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    kbd_mode::main(std::env::args_os())
}
