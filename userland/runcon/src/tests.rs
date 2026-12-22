use super::*;

struct Fake {
    current: Option<&'static str>,
    selinux: bool,
}
impl Kernel for Fake {
    fn current(&mut self) -> Option<Vec<u8>> {
        self.current.map(|c| c.as_bytes().to_vec())
    }
    fn selinux(&mut self) -> bool {
        self.selinux
    }
}

fn call(fake: &mut Fake, args: &[&str]) -> (u8, String, String) {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run("/usr/bin/runcon", &args, fake, &mut out, &mut err);
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

fn plain() -> Fake {
    Fake { current: None, selinux: false }
}

#[test]
fn the_refusal_names_the_command_as_invoked() {
    let (status, out, err) = call(&mut plain(), &["a:b:c:d", "true"]);
    assert_eq!((status, out.as_str()), (125, ""));
    assert_eq!(err, "runcon: /usr/bin/runcon may be used only on a SELinux kernel\n");
}

#[test]
fn options_end_at_the_first_operand() {
    // Options after the command belong to the command. Read as runcon's,
    // --help would print the usage and succeed, and -x would be refused
    // as an invalid option.
    let refusal = (125, String::new(), "runcon: /usr/bin/runcon may be used only on a SELinux kernel\n".to_string());
    assert_eq!(call(&mut plain(), &["a:b:c:d", "true", "--help"]), refusal);
    assert_eq!(call(&mut plain(), &["a:b:c:d", "true", "-x"]), refusal);
    // The same options before the context are runcon's.
    assert_eq!(call(&mut plain(), &["--help", "a:b:c:d", "true"]).0, 0);
    assert_eq!(call(&mut plain(), &["-x", "a:b:c:d", "true"]).2, "runcon: invalid option -- 'x'\nTry 'runcon --help' for more information.\n");
    assert_eq!(call(&mut plain(), &["-t"]).0, 125);
}

#[test]
fn a_kernel_with_a_context_shows_it() {
    let mut fake = Fake { current: Some("u:r:t:s0"), selinux: true };
    assert_eq!(call(&mut fake, &[]), (0, "u:r:t:s0\n".into(), String::new()));
    assert_eq!(call(&mut fake, &["-c"]).2, "runcon: failed to get current context: Invalid argument\n");
    let (status, _, err) = call(&mut fake, &["-t", "x", "true"]);
    assert_eq!(status, 125);
    assert_eq!(err, "runcon: this build cannot run a command in another security context\n");
}

#[test]
fn help_and_version() {
    let (status, out, _) = call(&mut plain(), &["--help"]);
    assert_eq!(status, 0);
    assert!(out.starts_with("Usage: runcon CONTEXT COMMAND [ARG]...\n"));
    let (status, out, _) = call(&mut plain(), &["--version"]);
    assert_eq!(status, 0);
    assert!(out.starts_with("runcon (Wonderland) "));
}
