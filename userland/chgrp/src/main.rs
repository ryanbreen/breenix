#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    chgrp::main(std::env::args_os())
}
