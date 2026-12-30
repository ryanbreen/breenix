use std::path::Path;

fn run(root: &Path, args: &[String]) -> Result<(), String> {
    if !args.is_empty() {
        return Err("usage: etc-reconcile".into());
    }
    let report = libbreenix::etc_reconcile::reconcile_selected(root)?;
    if !report.staged {
        libbreenix::etc_reconcile::complete(root, breenix_suite::layout::TABLE)?;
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
