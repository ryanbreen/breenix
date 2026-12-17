//! Read ownership, native names, and symlink targets directly inside
//! the disposable Linux filesystem.
use std::{
    env, fs,
    io::{self, Write},
    path::Path,
    process::Command,
};

fn run() -> Result<i32, Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let id = args.next().ok_or("missing case")?;
    let suite = bu_case::Suite::parse(&fs::read_to_string("/manifest.json")?)?;
    let case = suite
        .cases
        .iter()
        .find(|c| id == c.id.as_str())
        .ok_or("unknown case")?;
    let status = Command::new(args.next().ok_or("missing command")?)
        .args(args)
        .status()?;
    let tree = case.record_tree(Path::new("."))?;
    let mut output = io::stdout().lock();
    output.write_all(&tree)?;
    output.write_all(&(tree.len() as u64).to_le_bytes())?;
    output.flush()?;
    status
        .code()
        .ok_or_else(|| "command terminated by signal".into())
}

fn main() {
    std::process::exit(run().unwrap_or_else(|e| {
        eprintln!("tree capture: {e}");
        125
    }));
}
