use std::path::Path;

fn run(root: &Path, args: &[String]) -> Result<(), String> {
    if !args.is_empty() {
        return Err("usage: etc-reconcile".into());
    }
    for name in libbreenix::etc_reconcile::reconcile_selected(root)? {
        println!("[etc-reconcile] kept local /etc/{}; wrote .factory sibling", name);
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
