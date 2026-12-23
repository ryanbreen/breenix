//! The suite runs where files keep no ACL, so it shows the entries a mode
//! gives. These cover output with ACLs, as the reference (acl 2.3.2) printed
//! it on a filesystem that keeps them, and the help and version output.
use super::*;
use bu_acl::Entry;

fn acl(entries: &[(u16, u32, u16)]) -> Acl {
    let mut acl = Acl(entries.iter().map(|&(t, i, p)| Entry::new(t, i, p)).collect());
    acl.sort();
    acl
}

fn with_mask(mask: u16) -> Acl {
    acl(&[(USER_OBJ, 0, 6), (USER, 4321, 6), (GROUP_OBJ, 0, 4), (GROUP, 4322, 1), (MASK, 0, mask), (OTHER, 0, 0)])
}

fn text(acl: &Acl, prefix: &str, o: &Options) -> String {
    let mut text = Vec::new();
    entries(&mut text, acl, prefix, o);
    String::from_utf8(text).unwrap()
}

#[test]
fn effective_rights_follow_the_mask() {
    let numeric = Options { numeric: true, ..Options::default() };
    assert_eq!(
        text(&with_mask(7), "", &numeric),
        "user::rw-\nuser:4321:rw-\ngroup::r--\ngroup:4322:--x\nmask::rwx\nother::---\n"
    );
    assert_eq!(
        text(&with_mask(4), "", &numeric),
        "user::rw-\nuser:4321:rw-\t#effective:r--\ngroup::r--\ngroup:4322:--x\t#effective:---\nmask::r--\nother::---\n"
    );
    let all = Options { numeric: true, all_effective: true, ..Options::default() };
    assert_eq!(
        text(&with_mask(4), "", &all),
        "user::rw-\nuser:4321:rw-\t#effective:r--\ngroup::r--\t#effective:r--\ngroup:4322:--x\t#effective:---\nmask::r--\nother::---\n"
    );
    let none = Options { numeric: true, no_effective: true, ..Options::default() };
    assert!(!text(&with_mask(4), "", &none).contains('#'));
    // On a terminal: (40 - length) / 8 tabs.
    let terminal = Options { numeric: true, terminal: true, ..Options::default() };
    assert!(text(&with_mask(4), "", &terminal).contains("user:4321:rw-\t\t\t#effective:r--\n"));
    assert_eq!(
        text(&acl(&[(USER_OBJ, 0, 7), (USER, 4321, 5), (GROUP_OBJ, 0, 5), (MASK, 0, 5), (OTHER, 0, 5)]), "default:", &numeric),
        "default:user::rwx\ndefault:user:4321:r-x\ndefault:group::r-x\ndefault:mask::r-x\ndefault:other::r-x\n"
    );
}

#[test]
fn the_table_sets_the_lists_side_by_side() {
    let access = acl(&[(USER_OBJ, 0, 7), (GROUP_OBJ, 0, 5), (GROUP, 4323, 2), (MASK, 0, 7), (OTHER, 0, 5)]);
    let default = acl(&[(USER_OBJ, 0, 7), (USER, 4321, 5), (GROUP_OBJ, 0, 5), (MASK, 0, 5), (OTHER, 0, 5)]);
    assert_eq!(
        table(&access, &default, "root", "root", true),
        "USER   root      rwx  rwx\n\
         user   4321           r-x\n\
         GROUP  root      r-x  r-x\n\
         group  4323      -w-     \n\
         mask             rwx  r-x\n\
         other            r-x  r-x\n"
    );
    // What the mask takes away is in capitals.
    assert_eq!(
        table(&with_mask(4), &Acl::default(), "root", "root", true),
        "USER   root      rw-     \n\
         user   4321      rW-     \n\
         GROUP  root      r--     \n\
         group  4322      --X     \n\
         mask             r--     \n\
         other            ---     \n"
    );
}

fn call(args: &[&str]) -> (u8, String, String) {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, false, &mut &b""[..], &mut out, &mut err);
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

#[test]
fn usage_errors() {
    // bcapture leaves usage text to be written by hand; these are as the
    // reference wrote them.
    let usage = "Usage: getfacl [-aceEsRLPtpndvh] file ...\nTry `getfacl --help' for more information.\n";
    assert_eq!(call(&[]), (2, String::new(), usage.to_owned()));
    assert_eq!(call(&["-z", "f"]), (2, String::new(), format!("getfacl: invalid option -- 'z'\n{usage}")));
    assert_eq!(call(&["--bogus", "f"]), (2, String::new(), format!("getfacl: unrecognized option '--bogus'\n{usage}")));
}

#[test]
fn the_header_shows_the_special_bits() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("getfacl-flags-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let file = dir.join("f");
    fs::write(&file, b"").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o4755)).unwrap();
    let meta = fs::metadata(&file).unwrap();
    let path = file.to_str().unwrap();
    let result = call(&["-n", "-p", path]);
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(
        result,
        (
            0,
            format!(
                "# file: {path}\n# owner: {}\n# group: {}\n# flags: s--\nuser::rwx\ngroup::r-x\nother::r-x\n\n",
                meta.uid(),
                meta.gid()
            ),
            String::new()
        )
    );
}

#[test]
fn the_header_escapes_names_setfacl_could_misread() {
    // Unescaped, setfacl --restore trims `report ` to its sibling `report`.
    assert_eq!(escape(b"report "), b"report\\040");
    assert_eq!(escape(b"a\\b\tc\nd\x7f"), b"a\\134b\\011c\\012d\\177");
    assert_eq!(escape("dir/caf\u{e9}".as_bytes()), "dir/caf\u{e9}".as_bytes());
    let dir = std::env::temp_dir().join(format!("getfacl-escape-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("report "), b"").unwrap();
    let path = format!("{}/report ", dir.to_str().unwrap());
    let (status, out, _) = call(&["-p", &path]);
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(status, 0);
    assert!(out.starts_with(&format!("# file: {}/report\\040\n", dir.to_str().unwrap())), "{out}");
}

#[test]
fn help_and_version() {
    let (status, out, _) = call(&["--help"]);
    assert_eq!(status, 0);
    assert!(out.starts_with("getfacl (Wonderland) "));
    assert!(out.contains("\nUsage: getfacl [-aceEsRLPtpndvh] file ...\n"));
    for spelling in ["-v", "--version"] {
        let (status, out, _) = call(&[spelling]);
        assert_eq!(status, 0);
        assert!(out.starts_with("getfacl (Wonderland) "), "{spelling}");
    }
}
