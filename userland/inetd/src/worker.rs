//! The child drops credentials before dispatch. Only standard descriptors
//! survive exec, so no other listening socket reaches the service.
use super::*;
use bu_sys::process;
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) fn resolve(spec: &OsStr) -> io::Result<(u32, u32, Vec<u32>)> {
    let mut parts = spec.as_bytes().splitn(2, |b| matches!(b, b':' | b'.'));
    let user = parts.next().unwrap();
    let group = parts.next();
    // An explicit request to retain our own unprivileged credentials also
    // works in a sandbox with no access to the account database.
    let current = bu_sys::user_ids().1;
    if current != 0 && group.is_none() && number::<u32>(user) == Some(current) {
        return Ok((current, bu_sys::effective_gid(), Vec::new()));
    }
    let missing = || {
        bad(&format!(
            "unknown service user {:?}",
            OsStr::from_bytes(user)
        ))
    };
    let missing_group = |name| {
        bad(&format!(
            "unknown service group {:?}",
            OsStr::from_bytes(name)
        ))
    };
    #[cfg(not(target_os = "breenix"))]
    let (uid, gid, groups) = {
        use bu_sys::identity::*;
        let account = user_by_name(user)
            .or_else(|| user_by_uid(number(user)?))
            .ok_or_else(missing)?;
        let gid = match group {
            Some(g) => group_id(g)
                .or_else(|| {
                    let id = number(g)?;
                    group_name(id).map(|_| id)
                })
                .ok_or_else(|| missing_group(g))?,
            None => account.gid,
        };
        let groups = account.group_list()?;
        #[cfg(target_os = "macos")]
        let groups = limit_credential_groups(groups)?;
        (account.uid, gid, groups)
    };
    #[cfg(target_os = "breenix")]
    let (uid, gid, groups) = {
        use libbreenix::accounts::{
            lookup,
            parse::{Group, Passwd},
        };
        let passwd = bu_inet::config("/etc/passwd")?;
        let groups = bu_inet::config("/etc/group")?;
        let text = |b| std::str::from_utf8(b).map_err(|_| missing());
        let entry = passwd
            .split(|&b| b == 10)
            .filter_map(Passwd::parse)
            .find(|p| p.fields[0] == user || Some(p.uid) == number(user))
            .ok_or_else(missing)?;
        let account =
            lookup(text(&passwd)?, text(&groups)?, text(entry.fields[0])?).ok_or_else(missing)?;
        let gid = match group {
            Some(g) => groups
                .split(|&b| b == 10)
                .filter_map(Group::parse)
                .find(|p| p.fields[0] == g || Some(p.gid) == number(g))
                .map(|g| g.gid)
                .ok_or_else(|| missing_group(g))?,
            None => account.gid,
        };
        (account.uid, gid, account.groups)
    };
    if uid == u32::MAX || gid == u32::MAX {
        return Err(bad("invalid service identity"));
    }
    Ok((uid, gid, groups))
}

fn identity(spec: &OsStr) -> io::Result<()> {
    let (uid, gid, groups) = resolve(spec)?;
    let current = bu_sys::user_ids().1;
    if current != 0 {
        return if current == uid && bu_sys::effective_gid() == gid {
            Ok(())
        } else {
            Err(io::ErrorKind::PermissionDenied.into())
        };
    }
    process::setgroups(&groups)?;
    process::setgid(gid)?;
    process::setuid(uid)
}

pub fn run(args: &[OsString]) -> io::Result<()> {
    let [user, kind, program, words @ ..] = args else {
        return Err(bad("missing service"));
    };
    identity(user)?;
    if program != "internal" {
        let Some((zero, args)) = words.split_first() else {
            return Err(bad("missing argument zero"));
        };
        return Err(Command::new(program).arg0(zero).args(args).exec());
    }
    let fd = io::stdin().as_fd().try_clone_to_owned()?;
    if kind == "udp" {
        let s = UdpSocket::from(fd);
        let mut buf = [0; 65535];
        let (n, peer) = s.recv_from(&mut buf)?;
        let data = match s.local_addr()?.port() {
            7 => buf[..n].to_owned(),
            9 => return Ok(()),
            p => response(p, 0)?,
        };
        s.send_to(&data, peer)?;
    } else {
        let mut stream = if kind == "accept" {
            TcpListener::from(fd).accept()?.0
        } else {
            std::net::TcpStream::from(fd)
        };
        match stream.local_addr()?.port() {
            7 => {
                io::copy(&mut &stream, &mut &stream)?;
            }
            9 => {
                io::copy(&mut stream, &mut io::sink())?;
            }
            19 => {
                for n in (0..95).cycle() {
                    stream.write_all(&response(19, n)?)?
                }
            }
            p => stream.write_all(&response(p, 0)?)?,
        }
    }
    Ok(())
}

fn response(port: u16, offset: u8) -> io::Result<Vec<u8>> {
    if port == 19 {
        let mut row: Vec<_> = (0..72).map(|n| 32 + (offset + n) % 95).collect();
        row.extend(b"\r\n");
        return Ok(row);
    }
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs();
    match port {
        37 => Ok((seconds as u32)
            .wrapping_add(2208988800)
            .to_be_bytes()
            .into()),
        13 => bu_time::Timestamp::new(seconds as i64, 0)
            .and_then(|t| bu_time::Zone::utc().format(t, "%a %b %e %T %Y\r\n"))
            .map(String::into_bytes)
            .map_err(|_| bad("bad time")),
        _ => Err(bad("unknown internal service")),
    }
}
