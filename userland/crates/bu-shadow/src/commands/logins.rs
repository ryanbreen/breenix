//! lslogins(1). Only derive status from protected fields. Never print them.
use super::*;
use bu_utmp as ut;
use std::collections::BTreeMap;

const ALL:&str="USER UID GECOS HOMEDIR SHELL NOLOGIN PWD-LOCK PWD-EMPTY PWD-DENY PWD-METHOD GROUP GID SUPP-GROUPS SUPP-GIDS LAST-LOGIN LAST-TTY LAST-HOSTNAME FAILED-LOGIN FAILED-TTY HUSHED PWD-WARN PWD-CHANGE PWD-MIN PWD-MAX PWD-EXPIR CONTEXT PROC";
const LABELS: &[&str] = &[
    "Username",
    "UID",
    "Gecos field",
    "Home directory",
    "Shell",
    "No login",
    "Password is locked",
    "Password not required (empty)",
    "Login by password disabled",
    "Password encryption method",
    "Group",
    "GID",
    "Supplementary groups",
    "Supplementary group IDs",
    "Last login",
    "Last terminal",
    "Last hostname",
    "Last failed login",
    "Failed terminal",
    "Hushed",
    "Password expiration warn interval",
    "Password changed",
    "Minimum change time",
    "Maximum change time",
    "Password expiration",
    "Security context",
    "Running processes",
];

fn columns(a: &Args, detail: bool) -> Result<Vec<&'static str>> {
    let all = || ALL.split_whitespace().collect::<Vec<_>>();
    if detail || a.has("output-all") {
        return Ok(all());
    }
    let mut cols = vec!["UID", "USER"];
    for opt in &a.0.options {
        let extra = match opt.name {
            "acc-expiration" => "PWD-WARN PWD-MIN PWD-MAX PWD-CHANGE PWD-EXPIR",
            "failed" => "FAILED-LOGIN FAILED-TTY",
            "supp-groups" => "GID GROUP SUPP-GIDS SUPP-GROUPS",
            "last" => "LAST-TTY LAST-HOSTNAME LAST-LOGIN",
            "pwd" => "PWD-EMPTY PWD-LOCK PWD-DENY NOLOGIN HUSHED PWD-METHOD",
            "context" => "CONTEXT",
            _ => continue,
        };
        cols.extend(extra.split_whitespace());
    }
    if cols.len() == 2 {
        cols.extend(["PROC", "PWD-LOCK", "PWD-DENY", "LAST-LOGIN", "GECOS"])
    }
    if let Some(list) = a.get("output") {
        let list = if let Some(rest) = list.strip_prefix(b"+") {
            rest
        } else {
            cols.clear();
            list
        };
        for key in list.split(|b| *b == b',') {
            cols.push(
                ALL.split_whitespace()
                    .find(|v| v.as_bytes().eq_ignore_ascii_case(key))
                    .ok_or_else(|| format!("unknown column: {}", shown(key)))?,
            )
        }
    }
    Ok(cols)
}

fn table(root: &Path, file: &str, fields: usize) -> Result<Table> {
    let bytes = match fs::read(root.join("etc").join(file)) {
        Ok(b) => b,
        Err(e)
            if file == "shadow"
                && matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                ) =>
        {
            return Ok(vec![])
        }
        Err(e) => return Err(ioerr(e)),
    };
    Ok(bytes
        .split(|b| *b == b'\n')
        .map(|line| {
            line.split(|b| *b == b':')
                .take(fields + 1)
                .map(<[u8]>::to_vec)
                .collect::<Row>()
        })
        .filter(|r| r.len() == fields)
        .collect())
}

fn logfile(root: &Path, option: Option<&[u8]>, default: &str) -> Result<Option<fs::File>> {
    let value = option.map(path).unwrap_or_else(|| Path::new(default));
    if value
        .components()
        .any(|c| c == std::path::Component::ParentDir)
    {
        return Err("invalid log path".into());
    }
    let file = if value.is_absolute() {
        root.join(value.strip_prefix("/").unwrap())
    } else {
        value.to_path_buf()
    };
    match fs::File::open(file) {
        Ok(f) => Ok(Some(f)),
        Err(e)
            if option.is_none()
                && matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                ) =>
        {
            Ok(None)
        }
        Err(e) => Err(ioerr(e)),
    }
}

fn history(file: Option<fs::File>, failed: bool) -> Result<BTreeMap<Vec<u8>, ut::Record>> {
    use std::io::Read;
    let mut records = BTreeMap::new();
    if let Some(mut file) = file {
        let layout = ut::Layout::for_file(&mut file).map_err(ioerr)?;
        let mut buf = vec![0; layout.size()];
        for _ in 0..file.metadata().map_err(ioerr)?.len() / layout.size() as u64 {
            file.read_exact(&mut buf).map_err(ioerr)?;
            let r = ut::Record::decode(&buf, layout);
            if r.active() || failed && !r.user.is_empty() {
                records.insert(r.user.clone(), r);
            }
        }
    }
    Ok(records)
}

fn process_counts(root: &Path) -> BTreeMap<u32, usize> {
    let mut counts = BTreeMap::new();
    for item in fs::read_dir(root.join("proc"))
        .into_iter()
        .flatten()
        .flatten()
    {
        if parse::id(item.file_name().as_bytes()).is_none() {
            continue;
        }
        if let Ok(data) = fs::read(item.path().join("status")) {
            if let Some(uid) = data.split(|b| *b == b'\n').find_map(|line| {
                let field = line
                    .strip_prefix(b"Uid:")?
                    .trim_ascii_start()
                    .split(u8::is_ascii_whitespace)
                    .next()?;
                parse::id(field)
            }) {
                *counts.entry(uid).or_default() += 1;
            }
        }
    }
    counts
}
fn escaped(value: &[u8], quoted: bool) -> Vec<u8> {
    let mut out = Vec::new();
    for &b in value {
        if b.is_ascii_control()
            || if quoted {
                matches!(b, b'"' | b'\\')
            } else {
                b == b' '
            }
        {
            write!(out, "\\x{b:02x}").unwrap();
        } else {
            out.push(b)
        }
    }
    out
}

fn print_rows(cols: &[&str], rows: &[Row], a: &Args, detail: bool) -> Result<()> {
    let mut out = io::stdout().lock();
    let mut widths: Vec<_> = cols
        .iter()
        .map(|s| if a.has("noheadings") { 0 } else { s.len() })
        .collect();
    for row in rows {
        for (w, v) in widths.iter_mut().zip(row) {
            *w = (*w).max(v.len())
        }
    }
    let heading: Row = cols
        .iter()
        .map(|s| {
            if a.has("shell") {
                s.replace('-', "_").into_bytes()
            } else {
                s.as_bytes().to_vec()
            }
        })
        .collect();
    let assignments = a.has("export") || a.has("newline");
    let show_head = !a.has("noheadings") && !assignments && !detail;
    let aligned = !assignments && !a.has("raw") && !a.has("colon-separate");
    for row in show_head.then_some(&heading).into_iter().chain(rows) {
        let mut line = vec![];
        for (i, v) in row.iter().enumerate() {
            if detail {
                if v.is_empty() && !matches!(cols[i], "LAST-TTY" | "LAST-HOSTNAME") {
                    continue;
                }
                let label = format!("{}:", LABELS[i]);
                bu_utmp::column(&mut line, label.as_bytes(), 36);
                let value = match (cols[i], v.as_slice()) {
                    ("PWD-LOCK" | "PWD-EMPTY" | "PWD-DENY" | "NOLOGIN" | "HUSHED", b"0") => {
                        b"no".as_slice()
                    }
                    ("PWD-LOCK" | "PWD-EMPTY" | "PWD-DENY" | "NOLOGIN" | "HUSHED", b"1") => {
                        b"yes".as_slice()
                    }
                    _ => v,
                };
                bu_utmp::column(&mut line, value, 36);
                line.push(b'\n');
                continue;
            }
            if i > 0 {
                line.push(if a.has("colon-separate") {
                    b':'
                } else if a.has("newline") {
                    b'\n'
                } else {
                    b' '
                })
            }
            if assignments {
                line.extend_from_slice(&heading[i]);
                line.extend_from_slice(b"=\"");
                line.extend(escaped(v, true));
                line.push(b'"');
            } else if a.has("raw") {
                line.extend(escaped(v, false))
            } else if aligned && matches!(cols[i], "UID" | "GID" | "PROC") {
                line.resize(line.len() + widths[i] - v.len(), b' ');
                line.extend(v)
            } else if aligned && i + 1 < cols.len() {
                ut::column(&mut line, v, widths[i])
            } else {
                line.extend(v)
            }
        }
        if detail {
            line.extend_from_slice(b"\nLast logs:")
        }
        line.push(if a.has("print0") { 0 } else { b'\n' });
        out.write_all(&line).map_err(ioerr)?;
    }
    Ok(())
}
pub(super) fn run(root: &Path, a: &Args) -> Result<()> {
    let detail = match a.0.operands.as_slice() {
        [] => None,
        [s] => Some(s.as_bytes()),
        _ => return Err("expected one name".into()),
    };
    if ["colon-separate", "newline", "raw", "print0"]
        .iter()
        .filter(|k| a.has(k))
        .count()
        > 1
    {
        return Err(
            "mutually exclusive arguments: --colon-separate --newline --raw --print0".into(),
        );
    }
    if a.has("root") {
        trusted(root)?;
    }
    let cols = columns(a, detail.is_some())?;
    let fmt = match a.get("time-format").unwrap_or(b"short") {
        b"iso" => "%Y-%m-%dT%H:%M:%S%z",
        b"full" => "%a %b %e %H:%M:%S %Y",
        b"short" => "%Y-%b%d",
        _ => return Err("invalid time format".into()),
    };
    let zone = zone(root);
    let date = |s| ut::date(&zone, s, fmt).into_bytes();
    let day_format = if fmt.starts_with("%Y-%m") { "%F" } else { fmt };
    let groups = table(root, "group", 4)?;
    let shadow = table(root, "shadow", 9)?;
    let history_ok = |names: &[&str]| cols.iter().any(|s| names.contains(s));
    let last = history_ok(&["LAST-LOGIN", "LAST-TTY", "LAST-HOSTNAME"]);
    let success = history(
        if last {
            logfile(root, a.get("wtmp-file"), ut::HISTORY)?
        } else {
            None
        },
        false,
    )?;
    let failed = history(
        if history_ok(&["FAILED-LOGIN", "FAILED-TTY"]) {
            logfile(root, a.get("btmp-file"), ut::FAILED)?
        } else {
            None
        },
        true,
    )?;
    let mut indexed = if last {
        logfile(root, a.get("lastlog-file"), ut::LASTLOG)?
    } else {
        None
    };
    let counts = if cols.contains(&"PROC") {
        process_counts(root)
    } else {
        BTreeMap::new()
    };
    let mut users = table(root, "passwd", 7)?;
    users.sort_by_key(|r| parse::id(&r[2]));
    let mut rows = Vec::new();
    let flag = |yes| if yes { b"1".to_vec() } else { b"0".to_vec() };
    let defs = if a.has("system-accs") || a.has("user-accs") {
        let mut config = edit::Defaults::default();
        match fs::read(root.join("etc/login.defs")) {
            Ok(data) => config.parse(&data),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(ioerr(e)),
        }
        config
    } else {
        Default::default()
    };
    for u in users {
        let login = &u[0];
        let uid = number(&u[2])?;
        if a.has("user-accs") || a.has("system-accs") {
            let regular = uid == 0
                || (defs.number("UID_MIN", 1000)?..=defs.number("UID_MAX", 60000)?).contains(&uid);
            let system = (defs.number("SYS_UID_MIN", 101)?..=defs.number("SYS_UID_MAX", 999)?)
                .contains(&uid);
            if !(regular && a.has("user-accs") || system && a.has("system-accs")) {
                continue;
            }
        }
        if detail.is_some_and(|d| d != login)
            || a.get("logins")
                .is_some_and(|v| !members(v).any(|s| s == login || s == u[2]))
        {
            continue;
        }
        let explicit = |g: &Row| members(&g[3]).any(|v| v == login);
        if a.get("groups").is_some_and(|v| {
            !groups
                .iter()
                .any(|g| explicit(g) && members(v).any(|s| s == g[0] || s == g[2]))
        }) {
            continue;
        }
        let supp = |field: usize| {
            groups
                .iter()
                .filter(|g| explicit(g) && g[2] != u[3])
                .map(|g| g[field].as_slice())
                .collect::<Vec<_>>()
                .join(&b',')
        };
        let age = |i: usize| {
            index(&shadow, login)
                .map(|n| shadow[n][i].as_slice())
                .unwrap_or_default()
        };
        let password = age(1);
        let hash = password.strip_prefix(b"!").unwrap_or(password);
        let method = match hash.split(|b| *b == b'$').nth(1) {
            Some(b"6") => "SHA512",
            Some(b"5") => "SHA256",
            Some(b"y") => "YESCRYPT",
            _ => "",
        };
        let hist = success.get(login);
        let fail = failed.get(login);
        let entry = if let Some(file) = &mut indexed {
            ut::LastLogin::load(file, uid).map_err(ioerr)?
        } else {
            Default::default()
        };
        let mut row = Vec::new();
        for &col in &cols {
            let value = match col {
                "USER" => login.clone(),
                "UID" => u[2].clone(),
                "GID" => u[3].clone(),
                "GECOS" => u[4].clone(),
                "HOMEDIR" => u[5].clone(),
                "SHELL" => u[6].clone(),
                "GROUP" => groups
                    .iter()
                    .find(|g| g[2] == u[3])
                    .map(|g| g[0].clone())
                    .unwrap_or_default(),
                "SUPP-GIDS" => supp(2),
                "SUPP-GROUPS" => supp(0),
                "NOLOGIN" => flag(u[6].ends_with(b"/nologin") || u[6].ends_with(b"/false")),
                "HUSHED" => flag(
                    parse::absolute(&u[5])
                        && root.join(path(&u[5][1..])).join(".hushlogin").is_file(),
                ),
                "PWD-LOCK" | "PWD-EMPTY" | "PWD-DENY" if index(&shadow, login).is_none() => vec![],
                "PWD-LOCK" => flag(password.starts_with(b"!")),
                "PWD-EMPTY" => flag(hash.is_empty() || hash == b"*"),
                "PWD-DENY" => flag(!hash.is_empty() && method.is_empty()),
                "PWD-METHOD" => method.as_bytes().to_vec(),
                "PWD-MIN" => age(3).to_vec(),
                "PWD-MAX" => age(4).to_vec(),
                "PWD-WARN" => age(5).to_vec(),
                "PWD-CHANGE" | "PWD-EXPIR" => {
                    parse::id(age(if col == "PWD-CHANGE" { 2 } else { 7 }))
                        .map(|n| {
                            ut::date(&bu_time::Zone::utc(), i64::from(n) * 86400, day_format)
                                .into_bytes()
                        })
                        .unwrap_or_default()
                }
                "PROC" => counts
                    .get(&uid)
                    .copied()
                    .unwrap_or_default()
                    .to_string()
                    .into_bytes(),
                "FAILED-TTY" => fail.map(|r| r.line.clone()).unwrap_or_default(),
                "FAILED-LOGIN" => fail.map(|r| date(r.seconds)).unwrap_or_default(),
                "LAST-LOGIN" => hist
                    .map(|r| r.seconds)
                    .or((entry.seconds > 0).then_some(entry.seconds))
                    .map(date)
                    .unwrap_or_default(),
                "LAST-TTY" => hist.map(|r| &r.line).unwrap_or(&entry.line).clone(),
                "LAST-HOSTNAME" => hist.map(|r| &r.host).unwrap_or(&entry.host).clone(),
                _ => vec![],
            };
            row.push(value);
        }
        rows.push(row)
    }
    if detail.is_some() && rows.is_empty() {
        return Err("user not found".into());
    }
    print_rows(&cols, &rows, a, detail.is_some())
}
