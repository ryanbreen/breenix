#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    newgrp::main(std::env::args_os())
}
