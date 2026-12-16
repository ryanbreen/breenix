fn base(s: &[u8]) -> &[u8] {
    s.rsplit(|&b| b == b'/').next().unwrap_or_default()
}
pub fn matches_name(query: &[u8], path: &[u8]) -> bool {
    query == path || query == base(path)
}
pub fn script<'a>(argv: &'a [Vec<u8>], comm: &[u8]) -> Option<&'a [u8]> {
    let first = base(argv.first()?);
    let known = matches!(
        first,
        b"sh"
            | b"bash"
            | b"dash"
            | b"bsh"
            | b"ash"
            | b"zsh"
            | b"ksh"
            | b"perl"
            | b"ruby"
            | b"awk"
            | b"gawk"
    ) || first
        .strip_prefix(b"python")
        .is_some_and(|v| v.iter().all(|b| b.is_ascii_digit() || *b == b'.'));
    // For a shebang exec, comm names the script (at most 15 bytes),
    // even when argv[0] is a custom interpreter.
    let candidate = |arg: &[u8]| {
        let file = base(arg);
        known || (!comm.is_empty() && comm == &file[..file.len().min(15)])
    };
    let mut args = argv[1..].iter();
    while let Some(arg) = args.next() {
        if arg == b"--" {
            return args.next().filter(|arg| candidate(arg)).map(Vec::as_slice);
        }
        let shell = matches!(
            first,
            b"sh" | b"bash" | b"dash" | b"bsh" | b"ash" | b"zsh" | b"ksh"
        );
        if (shell && arg.starts_with(b"-") && arg.contains(&b'c'))
            || (!shell && (arg == b"-c" || arg == b"-e"))
        {
            return None;
        }
        if !arg.starts_with(b"-") {
            return candidate(arg).then_some(arg);
        }
    }
    None
}

#[test]
fn shell_terminator_and_inline_program() {
    let argv = [b"/bin/sh".to_vec(), b"--".to_vec(), b"/tmp/-a\xff".to_vec()];
    assert!(matches_name(b"-a\xff", script(&argv, b"sh").unwrap()));
    let argv = [b"sh".to_vec(), b"-ec".to_vec(), b"echo".to_vec()];
    assert_eq!(script(&argv, b"sh"), None);
}

#[test]
fn shebang_with_custom_interpreter() {
    let argv = [
        b"/w/myinterp".to_vec(),
        b"-f".to_vec(),
        b"/tmp/jobs".to_vec(),
    ];
    assert_eq!(script(&argv, b"jobs"), Some(b"/tmp/jobs".as_slice()));
    assert_eq!(script(&argv, b"myinterp"), None);
}
