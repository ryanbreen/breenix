fn base(s: &[u8]) -> &[u8] {
    s.rsplit(|&b| b == b'/').next().unwrap_or_default()
}
pub fn matches_name(query: &[u8], path: &[u8]) -> bool {
    query == path || query == base(path)
}
pub fn script(argv: &[Vec<u8>]) -> Option<&[u8]> {
    let first = base(argv.first()?);
    if !matches!(
        first,
        b"sh"
            | b"bash"
            | b"dash"
            | b"bsh"
            | b"ash"
            | b"zsh"
            | b"ksh"
            | b"perl"
            | b"python"
            | b"python3"
            | b"ruby"
            | b"awk"
    ) {
        return None;
    }
    let mut args = argv[1..].iter();
    while let Some(arg) = args.next() {
        if arg == b"--" {
            return args.next().map(Vec::as_slice);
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
            return Some(arg);
        }
    }
    None
}

#[test]
fn shell_terminator_and_inline_program() {
    let argv = [b"/bin/sh".to_vec(), b"--".to_vec(), b"/tmp/-a\xff".to_vec()];
    assert!(matches_name(b"-a\xff", script(&argv).unwrap()));
    let argv = [b"sh".to_vec(), b"-ec".to_vec(), b"echo".to_vec()];
    assert_eq!(script(&argv), None);
}
