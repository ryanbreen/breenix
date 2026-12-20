//! Run visudo with scripted editors on a policy in a scratch directory.
use std::{
    fs::{self, File, Permissions},
    io::Write,
    os::{
        fd::AsFd,
        unix::fs::{MetadataExt, PermissionsExt},
    },
    path::PathBuf,
    process::{Command, Output, Stdio},
};

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("visudo-{name}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let this = Self(fs::canonicalize(dir).unwrap());
        this.put(
            "sudoers",
            "ua ALL=ALL\n@include local\n@includedir d\n",
            0o440,
        );
        this.put("local", "ub ALL=ALL\n", 0o640);
        fs::create_dir(this.0.join("d")).unwrap();
        this.put("d/drop", "ux ALL=ALL\n", 0o440);
        this
    }
    fn put(&self, name: &str, text: &str, mode: u32) {
        let path = self.0.join(name);
        let _ = fs::remove_file(&path);
        fs::write(&path, text).unwrap();
        fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    }
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.0.join(name)).unwrap()
    }
    /// `script` is the editor. The edited file is its last argument.
    fn run(&self, args: &[&str], script: &str, input: &str) -> Output {
        self.put(
            "editor",
            &format!("#!/bin/sh\nfor f; do :; done\n{script}\n"),
            0o755,
        );
        let mut child = Command::new(env!("CARGO_BIN_EXE_visudo"))
            .args(args)
            .current_dir(&self.0)
            .env("SUDO_EDITOR", self.0.join("editor"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // visudo may end without reading its input.
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        child.wait_with_output().unwrap()
    }
    fn no_copies(&self) {
        for name in ["sudoers.tmp", "local.tmp", "d/drop.tmp"] {
            assert!(!self.0.join(name).exists(), "{name}");
        }
    }
}
fn err(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn a_good_edit_is_installed_in_one_step() {
    let dir = Scratch::new("good");
    let before = fs::metadata(dir.0.join("sudoers")).unwrap();
    let done = dir.run(
        &["-f", "sudoers"],
        "echo \"$f\" >>names; echo 'uz ALL=ALL' >>\"$f\"",
        "",
    );
    assert_eq!((done.status.code(), err(&done).as_str()), (Some(0), ""));
    assert!(
        dir.read("sudoers").ends_with("uz ALL=ALL\n")
            && dir.read("local").ends_with("uz ALL=ALL\n")
    );
    // The files of an include directory are not edited.
    let names = dir.read("names");
    let names: Vec<_> = names
        .lines()
        .map(|name| name.rsplit('/').next().unwrap())
        .collect();
    assert_eq!(names, ["sudoers.tmp", "local.tmp"]);
    let after = fs::metadata(dir.0.join("sudoers")).unwrap();
    assert!(after.ino() != before.ino() && after.mode() & 0o7777 == 0o440);
    assert_eq!(
        fs::metadata(dir.0.join("local")).unwrap().mode() & 0o7777,
        0o640
    );
    dir.no_copies();
    // -I leaves the included file alone, and an unchanged copy is not installed.
    let done = dir.run(&["-I", "sudoers"], "echo \"$f\" >>more", "");
    assert!(
        done.status.success() && err(&done).ends_with(" sudoers unchanged\n"),
        "{}",
        err(&done)
    );
    assert_eq!(dir.read("more").lines().count(), 1);
    assert_eq!(
        fs::metadata(dir.0.join("sudoers")).unwrap().ino(),
        after.ino()
    );
}

/// The check must see the edit, whatever names lead to the file.
#[test]
fn links_lead_to_the_file_that_is_checked() {
    let scratch = Scratch::new("links");
    std::os::unix::fs::symlink("sudoers", scratch.0.join("link")).unwrap();
    std::os::unix::fs::symlink(".", scratch.0.join("here")).unwrap();
    for name in ["link", "here/sudoers", "./sudoers"] {
        let before = scratch.read("sudoers");
        let out = scratch.run(&["-If", name], "echo wrong >> \"$f\"", "x\n");
        assert!(err(&out).contains(&format!("{name}:4:")), "{out:?}");
        assert_eq!(scratch.read("sudoers"), before);
        let out = scratch.run(&["-If", name], "echo '# more' >> \"$f\"", "");
        assert!(
            out.status.success() && scratch.read("sudoers").ends_with("# more\n"),
            "{out:?}"
        );
        scratch.put("sudoers", &before, 0o440);
    }
    assert!(scratch.0.join("link").is_symlink());
}

#[test]
fn an_error_asks_what_now() {
    let dir = Scratch::new("bad");
    let old = dir.read("sudoers");
    let bad = "echo \"$*\" >>calls; echo 'uz ALL' >>\"$f\"";
    // Without an answer, or with x, the file stays.
    for input in ["", "x\n"] {
        let done = dir.run(&["-I", "sudoers"], bad, input);
        assert!(
            err(&done).contains("sudoers:4:7: syntax error: '=' was expected"),
            "{}",
            err(&done)
        );
        assert!(err(&done).contains("What now? ") && dir.read("sudoers") == old);
        dir.no_copies();
    }
    // Any other answer explains, and e edits at the line of the error.
    fs::remove_file(dir.0.join("calls")).unwrap();
    let mended = format!(
        "if [ -e calls ]; then echo \"$*\" >>calls; echo 'uz ALL=ALL' >\"$f\"; else {bad}; fi"
    );
    let done = dir.run(&["-I", "sudoers"], &mended, "y\ne\n");
    assert!(
        done.status.success() && err(&done).contains("Options are:"),
        "{}",
        err(&done)
    );
    assert_eq!(dir.read("sudoers"), "uz ALL=ALL\n");
    assert!(
        dir.read("calls").lines().nth(1).unwrap().starts_with("+4 "),
        "{}",
        dir.read("calls")
    );
    // Q installs it with its error.
    let done = dir.run(&["-I", "sudoers"], "echo bad >\"$f\"", "Q\n");
    assert!(done.status.success() && dir.read("sudoers") == "bad\n");
    // An error that was there already brings the file up, wherever it is.
    dir.put("sudoers", &old, 0o440);
    dir.put("d/drop", "bad\n", 0o440);
    let done = dir.run(
        &["-I", "sudoers"],
        "case $f in *drop.tmp) echo 'ux ALL=ALL' >\"$f\" ;; esac",
        "",
    );
    assert!(
        done.status.success() && dir.read("d/drop") == "ux ALL=ALL\n",
        "{}",
        err(&done)
    );
}

#[test]
fn an_unlocked_draft_is_preserved_before_starting_the_editor() {
    let dir = Scratch::new("saved");
    let policy = fs::read(dir.0.join("sudoers")).unwrap();
    let saved = b"# unfinished edit \xff\n";
    // The draft is named as the policy was, here by its full name.
    let whole = format!("{}", dir.0.join("sudoers").display());
    for (name, given) in [
        ("sudoers.tmp", "sudoers"),
        ("local.tmp", "sudoers"),
        ("sudoers.tmp", &whole),
    ] {
        let draft = dir.0.join(name);
        fs::write(&draft, saved).unwrap();
        let done = dir.run(&["-f", given], ": >started; exit 3", "");
        assert_eq!(done.status.code(), Some(1));
        assert_eq!(fs::read(dir.0.join("sudoers")).unwrap(), policy);
        assert_eq!(fs::read(&draft).unwrap(), saved);
        let shown = if given == whole {
            format!("{whole}.tmp")
        } else {
            name.into()
        };
        let want = format!("visudo: {shown}: File exists\n");
        assert_eq!(err(&done), want, "{done:?}");
        assert!(!dir.0.join("started").exists());
        fs::remove_file(draft).unwrap();
        dir.no_copies();
    }
}

/// A file that the draft's name came to lead to, other than a save of the
/// draft itself, is neither taken over nor removed.
#[test]
fn a_failed_editor_cannot_leave_cleanup_pointing_at_another_file() {
    let dir = Scratch::new("replacement");
    let policy = dir.read("sudoers");
    dir.put("keep", "# keep this\n", 0o600);
    for (link, links) in [("ln keep", 2), ("ln -s keep", 1)] {
        let script = format!("rm \"$f\" && {link} \"$f\" || exit 2; exit 3");
        let done = dir.run(&["-I", "sudoers"], &script, "");
        assert_eq!(done.status.code(), Some(1), "{done:?}");
        assert_eq!(dir.read("sudoers"), policy);
        assert_eq!(dir.read("keep"), "# keep this\n");
        assert_eq!(fs::metadata(dir.0.join("keep")).unwrap().nlink(), links);
        assert!(fs::symlink_metadata(dir.0.join("sudoers.tmp")).is_ok());
        fs::remove_file(dir.0.join("sudoers.tmp")).unwrap();
    }
}

/// An editor that saves by rename and then ends by a hangup, alone or with
/// visudo: the saved draft is removed, so the next visudo starts.
#[test]
fn a_hangup_after_a_save_by_rename_lets_the_next_visudo_start() {
    use std::os::unix::process::ExitStatusExt;
    let dir = Scratch::new("rename-hup");
    let policy = dir.read("sudoers");
    let local = dir.read("local");
    let save = rename_save("# not kept");
    for (kill, code, signal) in [
        ("kill -HUP $$", Some(1), None),
        ("kill -HUP $PPID; kill -HUP $$", None, Some(1)),
    ] {
        let done = dir.run(&["sudoers"], &format!("{save} && {kill}"), "");
        assert_eq!(
            (done.status.code(), done.status.signal()),
            (code, signal),
            "{done:?}"
        );
        assert_eq!(
            (dir.read("sudoers"), dir.read("local")),
            (policy.clone(), local.clone())
        );
        assert!(!dir.0.join("stage").exists());
        dir.no_copies();
    }
    let next = dir.run(&["-I", "sudoers"], "echo '# ok' >>\"$f\"", "");
    assert!(next.status.success(), "{next:?}");
    assert!(dir.read("sudoers").ends_with("# ok\n"));
}

#[test]
fn a_save_by_rename_is_installed_only_after_validation() {
    let dir = Scratch::new("rename");
    let save = "echo 'ua ALL=ALL' >new && mv new \"$f\"";
    let done = dir.run(&["-I", "sudoers"], save, "");
    assert!(done.status.success(), "{done:?}");
    assert_eq!(dir.read("sudoers"), "ua ALL=ALL\n");
    dir.no_copies();
}

/// Breenix vi, ex, and ed save through a 0600 stage renamed over the draft.
fn rename_save(line: &str) -> String {
    format!("cp \"$f\" stage && chmod 600 stage && echo '{line}' >>stage && mv stage \"$f\"")
}

#[test]
fn x_after_a_save_by_rename_lets_the_next_visudo_start() {
    let dir = Scratch::new("rename-x");
    let policy = dir.read("sudoers");
    let done = dir.run(&["-I", "sudoers"], &rename_save("uz ALL"), "x\n");
    assert!(
        err(&done).contains("What now? ") && done.status.success(),
        "{done:?}"
    );
    assert_eq!(dir.read("sudoers"), policy);
    dir.no_copies();
    let next = dir.run(&["-I", "sudoers"], "echo '# ok' >>\"$f\"", "");
    assert!(next.status.success(), "{next:?}");
    assert!(dir.read("sudoers").ends_with("# ok\n"));
}

/// Start visudo with a bad edit, wait for its question, and signal it.
fn signal_at_the_prompt(dir: &Scratch, signal: &str) -> std::process::ExitStatus {
    use std::io::Read;
    dir.put(
        "editor",
        "#!/bin/sh\nfor f; do :; done\necho 'uz ALL' >>\"$f\"\n",
        0o755,
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_visudo"))
        .args(["-I", "sudoers"])
        .current_dir(&dir.0)
        .env("SUDO_EDITOR", dir.0.join("editor"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let mut seen = Vec::new();
    let mut byte = [0];
    while !seen.ends_with(b"What now? ") {
        assert_eq!(stderr.read(&mut byte).unwrap(), 1, "{seen:?}");
        seen.push(byte[0]);
    }
    let sent = Command::new("kill")
        .args([signal, &child.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
    child.wait().unwrap()
}

#[test]
fn a_signal_at_the_prompt_lets_the_next_visudo_start() {
    use std::os::unix::process::ExitStatusExt;
    let dir = Scratch::new("prompt-signal");
    let policy = dir.read("sudoers");
    for (name, number) in [("-INT", 2), ("-HUP", 1)] {
        let status = signal_at_the_prompt(&dir, name);
        assert_eq!(status.signal(), Some(number), "{status:?}");
        assert_eq!(dir.read("sudoers"), policy);
        dir.no_copies();
    }
    let next = dir.run(&["-I", "sudoers"], "echo '# ok' >>\"$f\"", "");
    assert!(next.status.success(), "{next:?}");
}

#[test]
fn ctrl_c_in_the_editor_is_the_editor_s_but_a_hangup_ends_visudo() {
    use std::os::unix::process::ExitStatusExt;
    let dir = Scratch::new("editor-signal");
    let policy = dir.read("sudoers");
    // The terminal sends its keys' signals to visudo too.
    let done = dir.run(
        &["-I", "sudoers"],
        "kill -INT $PPID; kill -QUIT $PPID; echo '# kept' >>\"$f\"",
        "",
    );
    assert!(done.status.success(), "{done:?}");
    assert!(dir.read("sudoers").ends_with("# kept\n"));
    dir.put("sudoers", &policy, 0o440);
    // Saved in place, and saved by rename after the signal.
    let rename = format!("kill -TERM $PPID; {}", rename_save("# not kept"));
    for (save, number) in [
        ("kill -HUP $PPID; echo '# not kept' >>\"$f\"", 1),
        (rename.as_str(), 15),
    ] {
        let done = dir.run(&["-I", "sudoers"], save, "");
        assert_eq!(done.status.signal(), Some(number), "{done:?}");
        assert_eq!(dir.read("sudoers"), policy);
        dir.no_copies();
    }
}

#[test]
fn a_successful_rename_save_leaves_no_draft_blocking_the_next_edit() {
    let dir = Scratch::new("next");
    let save = "echo 'ua ALL=ALL' >copy && mv copy \"$f\"";
    let new = dir.run(&["new"], save, "");
    let unchanged = dir.run(&["-I", "sudoers"], "cat \"$f\" >copy && mv copy \"$f\"", "");
    assert!(new.status.success() && unchanged.status.success());
    assert_eq!(dir.read("new"), "ua ALL=ALL\n");
    assert_eq!(
        ["new.tmp", "sudoers.tmp"].map(|name| dir.0.join(name).exists()),
        [false, false]
    );
}

#[test]
fn a_replaced_include_cannot_cause_a_partial_install() {
    let dir = Scratch::new("include");
    let policy = dir.read("sudoers");
    let local = dir.read("local");
    let done = dir.run(
        &["sudoers"],
        r#"case "$f" in
             *local.tmp) rm "$f" && ln -s local "$f" ;;
             *) echo '# changed' >> "$f" ;;
           esac"#,
        "",
    );
    assert_eq!(done.status.code(), Some(1));
    assert_eq!(dir.read("sudoers"), policy);
    assert_eq!(dir.read("local"), local);
    assert!(dir.0.join("local.tmp").is_symlink());
}

#[test]
fn an_install_failure_restores_earlier_edits() {
    let dir = Scratch::new("rollback");
    let policy = dir.read("sudoers");
    let local = dir.read("local");
    let before = fs::metadata(dir.0.join("sudoers")).unwrap();
    dir.put("local.tmp.orig", "saved copy\n", 0o600);
    // Saved in place, and saved by rename.
    for save in ["echo '# edited' >> \"$f\"".into(), rename_save("# edited")] {
        let done = dir.run(&["sudoers"], &save, "");
        assert_eq!(done.status.code(), Some(1));
        assert!(err(&done).contains("local.tmp.orig"), "{done:?}");
        assert_eq!(dir.read("sudoers"), policy);
        let after = fs::metadata(dir.0.join("sudoers")).unwrap();
        assert_eq!((after.ino(), after.mode()), (before.ino(), before.mode()));
        assert_eq!(dir.read("local"), local);
        assert_eq!(dir.read("local.tmp.orig"), "saved copy\n");
        assert!(!dir.0.join("sudoers.tmp.orig").exists());
        dir.no_copies();
    }
}

#[test]
fn a_lost_edit_or_a_busy_file_changes_nothing() {
    let dir = Scratch::new("busy");
    let old = dir.read("sudoers");
    for (script, why) in [("exit 3", "failed, "), (": >\"$f\"", "copy is empty")] {
        let done = dir.run(&["sudoers"], script, "");
        assert!(
            done.status.code() == Some(1) && err(&done).contains(why),
            "{}",
            err(&done)
        );
        dir.no_copies();
    }
    let held = File::open(dir.0.join("sudoers")).unwrap();
    bu_sys::lock_exclusive(held.as_fd()).unwrap();
    let done = dir.run(&["sudoers"], "echo edited >\"$f\"", "");
    assert!(
        done.status.code() == Some(1) && err(&done).contains("busy, try again later."),
        "{}",
        err(&done)
    );
    drop(held);
    assert_eq!(dir.read("sudoers"), old);
    // A new file has only its draft to hold, and another visudo holds it.
    dir.put("new.tmp", "", 0o600);
    let held = File::open(dir.0.join("new.tmp")).unwrap();
    bu_sys::lock_exclusive(held.as_fd()).unwrap();
    let done = dir.run(&["new"], "echo edited >\"$f\"", "");
    assert_eq!(err(&done), "visudo: new busy, try again later.\n");
    drop(held);
    fs::remove_file(dir.0.join("new.tmp")).unwrap();
    // A new file appears only when the editor writes to it.
    assert!(dir.run(&["new"], ":", "").status.success() && !dir.0.join("new").exists());
    assert!(dir
        .run(&["new"], "echo 'ua ALL=ALL' >\"$f\"", "")
        .status
        .success());
    assert_eq!(
        fs::metadata(dir.0.join("new")).unwrap().mode() & 0o7777,
        0o440
    );
}

#[test]
fn check_mode_reports_each_file() {
    let dir = Scratch::new("check");
    let done = dir.run(&["-c", "sudoers"], "", "");
    let want = "sudoers: parsed OK\nlocal: parsed OK\nd/drop: parsed OK\n".to_string();
    assert_eq!(
        (done.status.code(), String::from_utf8(done.stdout).unwrap()),
        (Some(0), want)
    );
    assert!(dir.run(&["-c", "-P", "sudoers"], "", "").status.success());
    dir.put("sudoers", "ua ALL=ALL\n", 0o600);
    let done = dir.run(&["-cP", "sudoers"], "", "");
    assert!(done.status.code() == Some(1) && err(&done).contains("should be mode 0440"));
    let done = dir.run(&["-cq", "-"], "", "ua ALL\n");
    assert!(done.status.code() == Some(1) && done.stdout.is_empty() && done.stderr.is_empty());
    let done = dir.run(&["-c", "-"], "", "ua ALL=/n/\u{e9}\n");
    assert_eq!(done.stdout, b"stdin: parsed OK\n");
}
