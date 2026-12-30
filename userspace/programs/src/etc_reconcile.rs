use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;

fn said(path: &str) -> impl Fn(std::io::Error) -> String + '_ {
    move |e| format!("{path}: {e}")
}

/// Make those of /dev, /proc, and /sys that the root does not list. An older
/// image had no folders for them, since the kernel mounts there without one.
/// Their names lead to the mounts, so they are made through a second mount of
/// the root, which has no others in it.
fn mount_points() -> Result<Vec<&'static str>, String> {
    const PLACE: &str = "/run/etc-reconcile.root";
    let listed = fs::read_dir("/").map_err(said("/"))?.map(|entry| entry.map(|entry| entry.file_name()));
    let listed = listed.collect::<Result<Vec<_>, _>>().map_err(said("/"))?;
    let missing: Vec<(&str, u32)> = breenix_suite::layout::TABLE
        .lines()
        .filter_map(|line| match line.split_whitespace().collect::<Vec<_>>()[..] {
            ["dir", name @ ("dev" | "proc" | "sys"), mode, ..] => Some((name, u32::from_str_radix(mode, 8).ok()?)),
            _ => None,
        })
        .filter(|(name, _)| !listed.iter().any(|there| there == name))
        .collect();
    if missing.is_empty() {
        return Ok(Vec::new());
    }
    if let Err(e) = fs::DirBuilder::new().mode(0o700).create(PLACE) {
        if e.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(said(PLACE)(e));
        }
    }
    // SAFETY: a bind mount has no data.
    unsafe { libbreenix::fs::mount("/", PLACE, "none", libbreenix::fs::MS_BIND, std::ptr::null()) }.map_err(|e| format!("{PLACE}: {e}"))?;
    let made = missing.iter().try_for_each(|&(name, mode)| {
        let path = format!("{PLACE}/{name}");
        fs::create_dir(&path).and_then(|()| fs::set_permissions(&path, fs::Permissions::from_mode(mode))).map_err(said(&path))
    });
    libbreenix::fs::umount2(PLACE, 0).map_err(|e| format!("{PLACE}: {e}"))?;
    fs::remove_dir(PLACE).map_err(said(PLACE))?;
    made.map(|()| missing.into_iter().map(|(name, _)| name).collect())
}

fn run(root: &Path, args: &[String]) -> Result<(), String> {
    if !args.is_empty() {
        return Err("usage: etc-reconcile".into());
    }
    let report = libbreenix::etc_reconcile::reconcile_selected(root)?;
    if !report.staged {
        libbreenix::etc_reconcile::complete(root, breenix_suite::layout::TABLE)?;
    }
    // Without them only a listing of / lacks the three names, so a failure does not stop the rest.
    match mount_points() {
        Ok(made) => made.iter().for_each(|name| println!("made the folder /{name}, on which the kernel mounts")),
        Err(why) => println!("the folders below /dev, /proc, and /sys are not made: {why}"),
    }
    for line in report.lines() {
        println!("{line}");
    }
    if let Some(line) = report.restored_line() {
        println!("{line}");
    }
    if let Some(why) = libbreenix::accounts::policy::unusable(root) {
        eprintln!("etc-reconcile: {why}; sudo refuses everyone but root until it is repaired");
    }
    Ok(())
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if let Err(why) = run(Path::new("/"), &args) {
        eprintln!("etc-reconcile: {}", why);
        std::process::exit(1);
    }
}
