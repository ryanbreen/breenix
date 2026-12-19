#[path = "../src/peer.rs"]
mod peer;
fn run() -> std::io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let program = args.next().unwrap();
    let id = args.next().unwrap();
    let server = peer::Peer::start(program.to_str().unwrap(), id.to_str().unwrap())?;
    let result = std::process::Command::new(args.next().unwrap())
        .args(args)
        .status()?;
    server.finish()?;
    std::process::exit(result.code().unwrap_or(125))
}
fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(125)
    }
}
