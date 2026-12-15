//! Keep metadata and build inputs unprivileged. The publisher accepts bytes on
//! stdin and derives every writable path from its own compiled layout.
use super::*;
use selection::valid_hash;
use std::io::Read;
use std::os::unix::fs::MetadataExt;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Fields = BTreeMap<String, Json>;

fn placement(name: &str) -> Result<(PathBuf, u32, u32)> {
    if !identifier(name) {
        return Err("invalid package name".into());
    }
    for line in include_str!("../../../libs/libbreenix/src/layout.tsv").lines() {
        let row = line.split_whitespace().collect::<Vec<_>>();
        if let ["bin", pattern, dir, mode, gid] = row.as_slice() {
            if pattern.split_once('*').map_or(*pattern == name, |(a, b)| {
                name.strip_prefix(a).is_some_and(|rest| rest.ends_with(b))
            }) {
                return Ok((
                    Path::new("/").join(dir).join(name),
                    u32::from_str_radix(mode, 8)?,
                    gid.parse()?,
                ));
            }
        }
    }
    Err("missing binary layout".into())
}

fn oid(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn main_commit(tree: Json) -> Result<String> {
    let Json::Object(mut fields) = tree else {
        return Err("invalid tree stamp".into());
    };
    if !matches!(fields.get("dirty"), Some(Json::Bool(false))) {
        return Err("dirty or unstamped tree".into());
    }
    if let (Some(Json::String(commit)), Some(Json::String(main)), Some(Json::Bool(true))) = (
        fields.remove("commit"),
        fields.remove("origin_main"),
        fields.remove("ancestor_of_main"),
    ) {
        if oid(&commit) && oid(&main) {
            return Ok(commit);
        }
    }
    Err("tree is not stamped as an ancestor of origin/main".into())
}

pub(super) fn command(action: &str, args: &[String]) -> Result<()> {
    let [name, options @ ..] = args else {
        return Err("expected package".into());
    };
    let (path, mode, gid) = placement(name)?;
    if action == "__publish" {
        if bu_sys::user_ids() != (0, 0) {
            return Err("publisher requires root".into());
        }
        return publish(
            Path::new(STATE),
            name,
            &path,
            mode,
            gid,
            options,
            io::stdin().lock(),
        );
    }
    let _lock = run_lock()?;
    let mut cmd = Command::new("/usr/bin/sudo");
    cmd.args(["-n", "/usr/bin/btest", "__publish", name])
        .stdin(Stdio::null());
    if action == "install" && (options.is_empty() || options == ["--dry-run"]) {
        let selected = select(&args[..1], None)?;
        let stamp = selected
            .workspace
            .parent()
            .ok_or("missing workspace parent")?
            .join(".btest-tree.json");
        let commit = main_commit(Json::parse(&fs::read_to_string(stamp)?)?)?;
        let toolchain = fs::read_to_string(CURRENT)?;
        if toolchain.trim().is_empty() {
            return Err("empty toolchain id".into());
        }
        let pass = selected
            .graph
            .plan(name, toolchain.trim(), &Path::new(STATE).join("passed"))?;
        let hash = pass
            .passed_binary()?
            .ok_or("current inputs have not passed")?;
        let file = checked_binary(
            cargo(&selected.home, &selected.workspace),
            &selected.home.join(".cache/btest/target"),
            name,
            &hash,
        )?;
        let size = file.metadata()?.len();
        if !options.is_empty() {
            println!("{}  {}", hash, path.display());
            return Ok(());
        }
        cmd.args([&commit, &pass.digest, &hash, &size.to_string()])
            .stdin(file);
    } else if action != "rollback" || !options.is_empty() {
        return Err("expected install NAME [--dry-run] or rollback NAME".into());
    }
    let status = cmd.status()?;
    if !status.success() {
        return Err(format!("publisher {status}").into());
    }
    Ok(())
}

fn checked_binary(cmd: Command, cache: &Path, name: &str, hash: &str) -> Result<File> {
    // A failed run can replace the shared artifact without replacing the pass.
    let mut builds = release_build(cmd, cache);
    builds.arg("-p").arg(name);
    if let (_, Some(error)) = build(builds) {
        return Err(error.into());
    }
    let binary = cache
        .join(format!("{}-breenix/release", env::consts::ARCH))
        .join(name);
    if sha256(&binary)? != hash {
        return Err("built binary differs from passed SHA-256".into());
    }
    Ok(File::open(binary)?)
}

fn current(path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some(sha256(path)?)),
        Ok(_) => Err(format!("{} is not a regular file", path.display()).into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn stage(
    path: PathBuf,
    mut input: impl Read,
    len: u64,
    hash: &str,
    mode: u32,
    gid: u32,
) -> Result<Temp> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    let temp = Temp(path);
    if len == 0
        || io::copy(&mut input.by_ref().take(len.saturating_add(1)), &mut file)? != len
        || file.metadata()?.len() != len
        || sha256(&temp.0)? != hash
    {
        return Err("length or SHA-256 mismatch".into());
    }
    let uid = bu_sys::user_ids().1;
    if file.metadata()?.gid() != gid {
        std::os::unix::fs::chown(&temp.0, Some(uid), Some(gid))?;
    }
    fs::set_permissions(&temp.0, Permissions::from_mode(mode))?;
    let meta = file.metadata()?;
    if meta.uid() != uid || meta.gid() != gid || meta.mode() & 0o7777 != mode {
        return Err("owner or mode mismatch".into());
    }
    file.sync_all()?;
    Ok(temp)
}

// /var can be a separate mount. Keep the original bytes there and
// always commit (including rollback) by rename within the live directory.
fn publish(
    state: &Path,
    name: &str,
    path: &Path,
    mode: u32,
    gid: u32,
    args: &[String],
    input: impl Read,
) -> Result<()> {
    let installed = state.join("installed.json");
    let next = state.join("installed.next");
    if next.try_exists()? {
        return Err("interrupted publication: reconcile installed.next before continuing".into());
    }
    let mut records = match fs::read_to_string(&installed) {
        Ok(text) => match Json::parse(&text)? {
            Json::Object(map) => map,
            _ => return Err("invalid installed.json".into()),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => Fields::new(),
        Err(e) => return Err(e.into()),
    };
    let mut history = match records.remove(name) {
        Some(Json::Array(rows)) => rows,
        None => vec![],
        _ => return Err("invalid install history".into()),
    };
    let live = current(path)?;
    let dest = path.with_file_name(format!(".{name}.btest-new"));
    let prev = state.join("prev");
    let backup = |hash: &str| prev.join(format!("{name}-{}", &hash[..8]));
    let staged = match args {
        [commit, digest, hash, len] if oid(commit) && valid_hash(digest) && valid_hash(hash) => {
            let staged = stage(dest, input, len.parse()?, hash, mode, gid)?;
            if let Some(old) = &live {
                fs::create_dir_all(&prev)?;
                let copy = backup(old);
                let meta = fs::metadata(path)?;
                if meta.uid() != bu_sys::user_ids().1
                    || meta.gid() != gid
                    || meta.mode() & 0o7777 != mode
                {
                    return Err("previous owner or mode differs from layout".into());
                }
                match current(&copy)? {
                    Some(existing) if existing != *old => {
                        return Err("previous hash prefix collision".into())
                    }
                    Some(_) => (),
                    None => {
                        let saved = stage(
                            copy.with_extension("new"),
                            File::open(path)?,
                            meta.len(),
                            old,
                            mode,
                            gid,
                        )?;
                        fs::rename(&saved.0, &copy)?;
                        File::open(&prev)?.sync_all()?;
                    }
                }
            }
            let row = Json::object([
                ("name", name.into()),
                ("path", path.display().to_string().into()),
                ("sha256", hash.clone().into()),
                ("commit", commit.clone().into()),
                ("digest", digest.clone().into()),
                (
                    "timeUnixMs",
                    Json::number(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis()),
                ),
                ("previousSha256", live.map_or(Json::Null, Json::from)),
            ]);
            history.push(row);
            Some(staged)
        }
        [] => {
            let Some(Json::Object(row)) = history.pop() else {
                return Err("no install to roll back".into());
            };
            if !matches!(row.get("path"),Some(Json::String(p)) if Path::new(p)==path)
                || !matches!(row.get("sha256"),Some(Json::String(s)) if Some(s)==live.as_ref())
            {
                return Err("live binary differs from installation record".into());
            }
            match row.get("previousSha256") {
                Some(Json::Null) => None,
                Some(Json::String(old)) if valid_hash(old) => {
                    let copy = backup(old);
                    let file = File::open(copy)?;
                    let len = file.metadata()?.len();
                    Some(stage(dest, file, len, old, mode, gid)?)
                }
                _ => return Err("invalid previous hash".into()),
            }
        }
        _ => return Err("invalid publication arguments".into()),
    };
    if !history.is_empty() {
        records.insert(name.into(), Json::Array(history));
    }
    save(&next, Json::Object(records).to_string().as_bytes())?;
    if let Some(temp) = staged {
        fs::rename(&temp.0, path)?;
    } else {
        fs::remove_file(path)?;
    }
    File::open(path.parent().ok_or("no parent")?)?.sync_all()?;
    fs::rename(next, installed)?;
    File::open(state)?.sync_all()?;
    println!("{}", path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_rebuilds_over_a_failed_branch_and_checks_the_result() -> Result<()> {
        let dir = Stage(env::temp_dir().join(format!("btest-build-{}", process::id())));
        let release = dir.0.join(format!("{}-breenix/release", env::consts::ARCH));
        fs::create_dir_all(&release)?;
        let binary = release.join("yes");
        let source = dir.0.join("source");
        fs::write(&source, b"main")?;
        let hash = sha256(&source)?;
        fs::write(&binary, b"failed branch")?;
        let script = dir.0.join("bcargo");
        fs::write(&script, "cp source \"$6/$ARCH-breenix/release/$8\"\n")?;
        let build = || {
            let mut cmd = Command::new("sh");
            cmd.current_dir(&dir.0)
                .env("ARCH", env::consts::ARCH)
                .arg(&script);
            checked_binary(cmd, &dir.0, "yes", &hash)
        };
        let mut bytes = Vec::new();
        build()?.read_to_end(&mut bytes)?;
        assert_eq!(bytes, b"main");
        fs::write(source, b"different")?;
        assert_eq!(
            build().unwrap_err().to_string(),
            "built binary differs from passed SHA-256"
        );
        Ok(())
    }

    #[test]
    fn stamp_requires_explicit_clean_ancestry() {
        let stamp = |dirty, ancestor| {
            Json::object([
                ("dirty", Json::Bool(dirty)),
                ("ancestor_of_main", Json::Bool(ancestor)),
                ("commit", "a".repeat(40).into()),
                ("origin_main", "b".repeat(40).into()),
            ])
        };
        assert!(main_commit(stamp(false, true)).is_ok());
        assert!(main_commit(stamp(true, true)).is_err());
        assert!(main_commit(stamp(false, false)).is_err());
        assert!(main_commit(Json::object([])).is_err());
    }

    #[test]
    fn replacement_keeps_other_links_and_checks_both_copies() -> Result<()> {
        let dir = Stage(env::temp_dir().join(format!("btest-publish-{}", process::id())));
        fs::create_dir(&dir.0)?;
        let path = dir.0.join("yes");
        let other = dir.0.join("other");
        fs::write(&path, b"old")?;
        fs::set_permissions(&path, Permissions::from_mode(0o755))?;
        fs::hard_link(&path, &other)?;
        let gid = path.metadata()?.gid();
        let old = sha256(&path)?;
        let source = dir.0.join("built");
        fs::write(&source, b"new")?;
        let args = ["a".repeat(40), "b".repeat(64), sha256(&source)?, "3".into()];
        let apply =
            |args: &[String], input: &[u8]| publish(&dir.0, "yes", &path, 0o755, gid, args, input);
        assert!(apply(&args, b"ne").is_err());
        assert!(apply(&args, b"bad").is_err());
        assert_eq!(fs::read(&path)?, b"old");
        apply(&args, b"new")?;
        assert_eq!(fs::read(&path)?, b"new");
        assert_eq!(fs::read(&other)?, b"old");
        let copy = dir.0.join(format!("prev/yes-{}", &old[..8]));
        assert_eq!(fs::read(&copy)?, b"old");
        fs::write(&copy, b"bad")?;
        assert!(apply(&[], b"").is_err());
        assert_eq!(fs::read(&path)?, b"new");
        fs::write(copy, b"old")?;
        apply(&[], b"")?;
        assert_eq!(fs::read(&path)?, b"old");
        Ok(())
    }
}
