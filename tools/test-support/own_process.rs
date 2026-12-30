//! A test whose result depends on something that is one for the process: the
//! kernel's static tables, caches, budgets, clocks, and counters, which the
//! tests beside it in the same process use too.

/// Run test `name` of module `module` (its `module_path!()`) as `body`, in a
/// child process of this test binary that runs no other test.
pub(crate) fn in_own_process(module: &str, name: &str, body: impl FnOnce()) {
    const CHILD: &str = "BREENIX_TEST_IN_OWN_PROCESS";
    if std::env::var(CHILD).is_ok_and(|child| child == name) {
        return body();
    }
    let path = format!("{}::{name}", module.split_once("::").map_or(module, |(_, rest)| rest));
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &path, "--nocapture", "--test-threads=1"])
        .env(CHILD, name)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    print!("{stdout}");
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed"),
        "{path} in its own process: {}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}
