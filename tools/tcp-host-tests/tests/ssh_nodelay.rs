//! Compile the client and daemon setup code with an ABI recorder and a
//! transport that records its first protocol write at the handshake boundary.

use std::{env, fs, process::Command};

#[test]
fn ssh_sets_nodelay_on_the_transport_fd_before_its_first_write() {
    let client = include_str!("../../../userspace/programs/src/bssh.rs");
    let daemon = include_str!("../../../userland/sshd/src/server.rs");
    let fixture = include_str!("fixtures/ssh_nodelay.rs")
        .replace(
            "// CLIENT_SETUP",
            between(
                client,
                "    // Connect\n",
                "    println!(\"bssh: authenticated",
            ),
        )
        .replace(
            "// SERVER_ACCEPT",
            between(
                daemon,
                "        // Take the next connection. A lease then refuses any other peer.\n",
                "        let client = match &mut lease {",
            ),
        )
        .replace(
            "// SERVER_SETUP",
            between(
                daemon,
                "fn handle_connection(client: TcpStream, peer: Ipv4Addr, host_key: &HostKey, pubkey: bool) {",
                "    let account = match",
            ),
        );
    let dir = env::temp_dir().join(format!("breenix-ssh-nodelay-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let source = dir.join("fixture.rs");
    let binary = dir.join("fixture");
    fs::write(&source, fixture).unwrap();
    let compiler = env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let compile = Command::new(compiler)
        .args(["--test", "--edition=2021", "-Dwarnings"])
        .arg(&source)
        .arg("-o")
        .arg(&binary)
        .output()
        .unwrap();
    let run = compile
        .status
        .success()
        .then(|| Command::new(&binary).output().unwrap());
    fs::remove_dir_all(&dir).unwrap();
    assert!(
        compile.status.success(),
        "{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let run = run.unwrap();
    assert!(
        run.status.success(),
        "{}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr),
    );
}

fn between<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    let rest = source.split_once(start).unwrap().1;
    rest.split_once(end).unwrap().0
}
