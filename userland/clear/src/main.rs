//! Clear the display and, unless -x is given, scrollback.

use std::io::{self, Write};

fn main() -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    let keep_scrollback = std::env::args_os().skip(1).any(|arg| arg == "-x");
    stdout.write_all(clear::sequence(keep_scrollback))?;
    stdout.flush()
}
