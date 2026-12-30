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
fn mount_points(root: &Path) -> Result<Vec<&'static str>, String> {
    let (root, place) = (root.display().to_string(), root.join("run/etc-reconcile.root").display().to_string());
    // An earlier run that was stopped, or an older version of this program, can have left it.
    take_away(&place)?;
    let listed = fs::read_dir(&root).map_err(said(&root))?.map(|entry| entry.map(|entry| entry.file_name()));
    let listed = listed.collect::<Result<Vec<_>, _>>().map_err(said(&root))?;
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
    fs::DirBuilder::new().mode(0o700).create(&place).map_err(said(&place))?;
    // SAFETY: a bind mount has no data.
    let mounted = unsafe { libbreenix::fs::mount(&root, &place, "none", libbreenix::fs::MS_BIND, std::ptr::null()) };
    let made = mounted.map_err(|e| format!("{place}: {e}")).and_then(|()| {
        missing.iter().try_for_each(|&(name, mode)| {
            let path = format!("{place}/{name}");
            fs::create_dir(&path).and_then(|()| fs::set_permissions(&path, fs::Permissions::from_mode(mode))).map_err(said(&path))
        })
    });
    let gone = take_away(&place);
    made.and(gone).map(|()| missing.into_iter().map(|(name, _)| name).collect())
}

/// Take away the folder `place` with what is mounted there. Somebody who looks into the mount keeps it
/// for as long as that lasts, but its name goes now.
fn take_away(place: &str) -> Result<(), String> {
    while libbreenix::fs::umount2(place, libbreenix::fs::MNT_DETACH).is_ok() {}
    match fs::remove_dir(place) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(said(place)(e)),
        _ => Ok(()),
    }
}

fn run(root: &Path, args: &[String]) -> Result<(), String> {
    if !args.is_empty() {
        return Err("usage: etc-reconcile".into());
    }
    let mut report = libbreenix::etc_reconcile::reconcile_selected(root)?;
    // What fails here is told at the end, and the rest is done all the same.
    let completed = if report.staged { Ok(Vec::new()) } else { libbreenix::etc_reconcile::complete(root, breenix_suite::layout::TABLE) };
    let completed = completed.map(|corrected| report.corrected = corrected);
    // Without them only a listing of / lacks the three names, so a failure does not stop the rest.
    match mount_points(root) {
        Ok(made) => made.iter().for_each(|name| println!("made the folder /{name}, on which the kernel mounts")),
        Err(why) => println!("the folders below /dev, /proc, and /sys: {why}"),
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
    completed
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if let Err(why) = run(Path::new("/"), &args) {
        eprintln!("etc-reconcile: {}", why);
        std::process::exit(1);
    }
}
