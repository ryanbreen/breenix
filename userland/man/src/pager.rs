use std::{
    env,
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::{OsStrExt, OsStringExt},
    process::{Command, Stdio},
};

// man(1) PAGER accepts shell quoting but no pipelines. Keep page names
// and content out of command parsing. Only formatted bytes go to stdin.
fn command(value: &OsStr) -> io::Result<Command> {
    let mut args = Vec::new();
    let mut word = None::<Vec<u8>>;
    let mut quote = None;
    let mut bytes = value.as_bytes().iter().copied();
    while let Some(b) = bytes.next() {
        match b {
            b'\'' | b'"' if quote == Some(b) => quote = None,
            b'\'' | b'"' if quote.is_none() => {
                word.get_or_insert_default();
                quote = Some(b);
            }
            b'\\' if quote != Some(b'\'') => word.get_or_insert_default().push(
                bytes
                    .next()
                    .ok_or_else(|| io::Error::other("incomplete PAGER escape"))?,
            ),
            b'|' if quote.is_none() => {
                return Err(io::Error::other("PAGER cannot contain a pipeline"))
            }
            c if c.is_ascii_whitespace() && quote.is_none() => {
                args.extend(word.take().map(OsString::from_vec))
            }
            _ => word.get_or_insert_default().push(b),
        }
    }
    if quote.is_some() {
        return Err(io::Error::other("unclosed PAGER quote"));
    }
    args.extend(word.map(OsString::from_vec));
    let (program, rest) = args
        .split_first()
        .ok_or_else(|| io::Error::other("empty PAGER"))?;
    let mut cmd = Command::new(program);
    cmd.args(rest);
    Ok(cmd)
}

pub fn display(data: &[u8]) -> io::Result<()> {
    let pager = ["MANPAGER", "PAGER"]
        .iter()
        .filter_map(env::var_os)
        .find(|s| !s.is_empty());
    let cmd = command(pager.as_deref().unwrap_or(OsStr::new("less")))?;
    bu_sys::launch::with_pager_signals(|| run(cmd, pager.is_none(), data))
}

fn run(mut cmd: Command, default_pager: bool, data: &[u8]) -> io::Result<()> {
    let mut child = match cmd.stdin(Stdio::piped()).spawn() {
        Err(e) if default_pager && e.kind() == io::ErrorKind::NotFound => {
            return io::stdout().write_all(data)
        }
        result => result?,
    };
    let sent = child.stdin.take().unwrap().write_all(data);
    let status = child.wait()?;
    if !status.success() {
        return Err(io::Error::other(format!("pager: {status}")));
    }
    match sent {
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        other => other,
    }
}
