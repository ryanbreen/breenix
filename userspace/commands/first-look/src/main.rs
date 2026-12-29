//! first-look [CHECK...]: ask the live machine what a person asks it first, and compare each
//! answer with something else that is true in it. The checks are a shell script, since a
//! person types them; its suite runs them for `btest` (userspace/commands/btest/README.md).
use std::os::unix::process::CommandExt;
use std::process::Command;

fn main() {
    let words = std::env::args_os().skip(1);
    let error = Command::new("/bin/sh").args(["-c", include_str!("checks.sh"), "first-look"]).args(words).exec();
    eprintln!("first-look: /bin/sh: {error}");
    std::process::exit(127);
}
