#[path = "../src/peer.rs"]
mod peer;
fn run() -> std::io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let program = args.next().unwrap();
    let id = args.next().unwrap();
    let server = peer::Peer::start(program.to_str().unwrap(), id.to_str().unwrap())?;
    let mut child = std::process::Command::new(args.next().unwrap());
    let mut args = args.collect::<Vec<_>>();
    if program == "sendmail" {
        // Give the reference MTA a private queue and exactly one route.
        let port = peer::port("sendmail", id.to_str().unwrap()).unwrap();
        let local = std::net::Ipv4Addr::LOCALHOST;
        std::fs::create_dir("queue")?;
        std::fs::write("relay.cf", format!("V10\nDj[{local}]\nO QueueDirectory=/tmp/index/queue\nO DeliveryMode=i\nO LogLevel=0\nO DontProbeInterfaces=True\nO SuperSafe=False\nMlocal, P=/bin/false, A=false\nMprog, P=/bin/false, A=false\nMrelay, P=[IPC], F=mDFMuXa, E=\\r\\n, A=TCP $h {port}\nS3\nR$* < $+ > $*\t$: $2\nS0\nR$+\t$#relay $@ [{local}] $: $1\n"))?;
        let index = args.iter().position(|a| a == "/usr/sbin/sendmail").unwrap();
        args.insert(index + 1, "-C/tmp/index/relay.cf".into());
    }
    let result = child.args(args).status()?;
    server.finish()?;
    std::process::exit(result.code().unwrap_or(125))
}
fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(125)
    }
}
