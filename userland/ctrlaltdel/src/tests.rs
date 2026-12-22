use super::*;

struct Fake {
    hard: io::Result<bool>,
    set: Vec<bool>,
    privileged: bool,
}

impl Switch for Fake {
    fn hard(&mut self) -> io::Result<bool> {
        self.hard.as_ref().map(|b| *b).map_err(|e| e.kind().into())
    }
    fn set(&mut self, hard: bool) -> io::Result<()> {
        if !self.privileged {
            return Err(io::Error::from_raw_os_error(1));
        }
        self.set.push(hard);
        Ok(())
    }
}

fn call(fake: &mut Fake, args: &[&str]) -> (u8, String, String) {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, fake, &mut out, &mut err);
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

fn fake(hard: bool, privileged: bool) -> Fake {
    Fake {
        hard: Ok(hard),
        set: Vec::new(),
        privileged,
    }
}

#[test]
fn the_setting_reads_as_hard_or_soft() {
    // proc(5): a positive value restarts at once. Breenix starts at 0.
    assert_eq!(call(&mut fake(true, false), &[]).1, "hard\n");
    assert_eq!(call(&mut fake(false, false), &[]).1, "soft\n");
    let mut missing = fake(false, false);
    missing.hard = Err(io::ErrorKind::NotFound.into());
    assert_eq!(
        call(&mut missing, &[]),
        (1, String::new(), "ctrlaltdel: cannot read /proc/sys/kernel/ctrl-alt-del: No such file or directory\n".into())
    );
}

#[test]
fn hard_and_soft_switch_the_kernel() {
    let mut root = fake(false, true);
    assert_eq!(call(&mut root, &["hard"]).0, 0);
    assert_eq!(call(&mut root, &["soft", "ignored"]).0, 0);
    assert_eq!(root.set, [true, false]);
}

#[test]
fn errors_match_the_reference() {
    let mut user = fake(true, false);
    // The reference's refusal for an unprivileged caller in the pinned
    // image, which bcapture does not record.
    for args in [&["soft"][..], &["hard"], &["hard", "extra"]] {
        assert_eq!(
            call(&mut user, args),
            (1, String::new(), "ctrlaltdel: reboot: Operation not permitted\n".into()),
            "{args:?}"
        );
    }
    assert_eq!(call(&mut user, &["--", "hard"]).2, "ctrlaltdel: unknown argument: --\n");
    assert_eq!(call(&mut user, &["HARD"]).2, "ctrlaltdel: unknown argument: HARD\n");
    assert_eq!(
        call(&mut user, &["-x"]).2,
        "ctrlaltdel: invalid option -- 'x'\nTry 'ctrlaltdel --help' for more information.\n"
    );
    assert!(user.set.is_empty());
}
