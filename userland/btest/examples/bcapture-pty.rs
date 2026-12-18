//! Static in-container front end. Keep the program's native argv and env.
#[path = "../src/terminal.rs"]
mod terminal;

use std::{
    io::{self, Read, Write},
    os::unix::process::ExitStatusExt,
    time::{Duration, Instant},
};
fn capture() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "__pty-job")
    {
        return Ok(terminal::job(std::env::args_os().skip(2))?);
    }
    let mut args = std::env::args_os().skip(1);
    let timeout = args
        .next()
        .ok_or("timeout")?
        .to_str()
        .ok_or("timeout")?
        .parse()?;
    let script = bu_case::Script::parse(bu_case::json::Json::parse(
        args.next().ok_or("steps")?.to_str().ok_or("steps")?,
    )?)?;
    let mut command = terminal::command(&args.next().ok_or("program")?, Some(&script))?;
    let mut bytes = Vec::new();
    let pipe = args.next().ok_or("input")? == "pipe";
    if pipe {
        io::stdin().read_to_end(&mut bytes)?;
    }
    command.args(args);
    bu_sys::prepare_case_child(&mut command, &[]);
    let (status, out, err) = terminal::run(
        &mut command,
        &script,
        Instant::now() + Duration::from_millis(timeout),
        pipe.then_some(&bytes),
    )?;
    match status.code() {
        Some(code @ 0..=123) => println!("status {code}"),
        None if script.steps.iter().any(|s| match s {
            bu_case::Step::Signal(n)
            | bu_case::Step::Exit {
                expect_signal: Some(n),
                ..
            } => Some(*n) == status.signal(),
            _ => false,
        }) =>
        {
            println!("status signal:{}", status.signal().unwrap())
        }
        _ => return Err(format!("command failed: {status}").into()),
    }
    io::stdout().write_all(&out)?;
    io::stderr().write_all(&err)?;
    Ok(())
}
fn main() {
    if let Err(e) = capture() {
        eprintln!("{e}");
        std::process::exit(125);
    }
}
