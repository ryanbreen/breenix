use super::*;
use crate::process::capability::{ALL, SETFCAP, SETGID, SETUID, SYS_ADMIN};

fn u(id: u32) -> Kuid {
    Kuid::stored(id)
}

fn g(id: u32) -> Kgid {
    Kgid::stored(id)
}

/// A namespace in `parent` that user and group `owner` made.
fn made(parent: &UserNs, owner: u32) -> UserNs {
    UserNs::new(parent, (u(owner), g(owner)), owner == 0 || !parent.is_first(), 9, 77, None).unwrap()
}

fn who(ns: &UserNs, euid: u32, effective: u64) -> Holder<'_> {
    Holder { ns, euid: u(euid), effective }
}

fn writer(ns: &UserNs, id: u32, effective: u64) -> Writer<'_> {
    Writer { who: who(ns, id, effective), egid: g(id) }
}

fn bits(capabilities: &[u32]) -> u64 {
    capabilities.iter().fold(0, |all, one| all | 1 << one)
}

/// `made`, with user and group `owner` as its user and group 0.
fn mapped(parent: &UserNs, owner: u32) -> UserNs {
    let ns = made(parent, owner);
    let line = |id: u32| alloc::format!("0 {id} 1");
    let me = writer(&ns, owner, ALL);
    ns.write_setgroups(b"deny").unwrap();
    // The parent's own number of the owner.
    ns.write_map(MapOf::Users, line(parent.uid(u(owner))).as_bytes(), &me, &me).unwrap();
    ns.write_map(MapOf::Groups, line(parent.gid(g(owner))).as_bytes(), &me, &me).unwrap();
    ns
}

/// The rule, for each place where the asker and the owner of the object can be.
#[test]
fn a_capability_counts_only_over_what_its_namespace_owns() {
    let first = UserNs::FIRST;
    let child = mapped(&first, 1000);
    let grandchild = mapped(&child, 1000);
    let sibling = mapped(&first, 1000);
    let has = |holder: Holder<'_>, over: Over<'_>| holds_over(holder, SYS_ADMIN, over);
    // All of them inside is none outside.
    let inside = who(&child, 1000, ALL);
    assert!(has(inside, Over::Own) && has(inside, Over::Owner(&child)) && has(inside, Over::Owner(&grandchild)));
    for outside in [Over::First, Over::Owner(&first), Over::Owner(&sibling)] {
        assert!(!has(inside, outside));
        assert!(!has(who(&grandchild, 1000, ALL), outside));
    }
    assert!(!has(who(&grandchild, 1000, ALL), Over::Owner(&child)), "never over the one above");
    // The first namespace's reach everything, and only by the capability.
    for over in [Over::First, Over::Own, Over::Owner(&first), Over::Owner(&child), Over::Owner(&grandchild)] {
        assert!(has(who(&first, 0, ALL), over));
        assert!(!has(who(&first, 5, 0), over) && !has(who(&first, 5, bits(&[SETUID])), over));
    }
    // The maker has all of them in what it made and below, from the namespace above alone.
    assert!(has(who(&first, 1000, 0), Over::Owner(&child)) && has(who(&first, 1000, 0), Over::Owner(&grandchild)));
    assert!(!has(who(&first, 1001, 0), Over::Owner(&child)) && !has(who(&first, 1000, 0), Over::Owner(&first)));
    assert!(!has(who(&sibling, 1000, ALL), Over::Owner(&child)), "one user, but not above it");
    assert!(!has(who(&child, 1000, 0), Over::Owner(&child)), "being in it is no right by itself");
}

/// "A capability in the caller's user namespace counts only if both have an ID there."
#[test]
fn a_file_needs_an_id_for_its_user_and_its_group() {
    let ns = mapped(&UserNs::FIRST, 1000);
    let me = who(&ns, 1000, ALL);
    assert!(holds_over(me, SETUID, Over::File(u(1000), g(1000))));
    for (user, group) in [(0, 1000), (1000, 0), (0, 0), (65534, 65534)] {
        assert!(!holds_over(me, SETUID, Over::File(u(user), g(group))), "{user} {group}");
        assert_eq!(holds_over(me, SETUID, Over::FileOwner(u(user))), user == 1000);
    }
    assert!(holds_over(who(&UserNs::FIRST, 0, ALL), SETUID, Over::File(u(7), g(8))));
    assert!(!holds_over(who(&ns, 1000, 0), SETUID, Over::File(u(1000), g(1000))));
}

#[test]
fn an_id_goes_through_each_map_on_its_way() {
    let first = UserNs::FIRST;
    assert_eq!((first.user(0), first.user(u32::MAX), first.uid(u(5))), (Some(u(0)), None, 5));
    let root = writer(&first, 0, ALL);
    let outer = made(&first, 0);
    let text = b"0 100000 1000\n 2000   5 1\n010 7 1";
    assert_eq!(outer.write_map(MapOf::Users, text, &root, &root), Err(EINVAL), "10 is in the first line");
    outer.write_map(MapOf::Users, b"0 100000 1000\n 2000   5 1\n03000 7 1\n", &root, &root).unwrap();
    let there = |inside| outer.user(inside).map(Kuid::number);
    assert_eq!([0, 999, 1000, 2000, 3000, u32::MAX].map(there), [Some(100000), Some(100999), None, Some(5), Some(7), None]);
    let back = |kernel| outer.uid(u(kernel));
    assert_eq!([100000, 100999, 101000, 5, 0].map(back), [0, 999, OVERFLOW, 2000, OVERFLOW]);
    // Its groups have no map yet, so no group is one there.
    assert_eq!((outer.group(0), outer.gid(g(0)), outer.has_group(g(0))), (None, OVERFLOW, false));
    // One map deeper: each line must lie in one line of the parent's.
    let inner = made(&outer, 100000);
    let above = writer(&outer, 100000, ALL);
    assert_eq!(inner.write_map(MapOf::Users, b"0 990 10", &root, &root), Err(EPERM), "two levels above");
    assert_eq!(inner.write_map(MapOf::Users, b"0 990 11", &above, &above), Err(EPERM));
    inner.write_map(MapOf::Users, b"0 990 10", &above, &above).unwrap();
    assert_eq!((inner.user(9).map(Kuid::number), inner.uid(u(100990))), (Some(100999), 0));
    // What a map shows depends on who reads it.
    let shown = |ns: &UserNs, reader: &UserNs| {
        let mut text = alloc::string::String::new();
        ns.map_text(MapOf::Users, reader, &mut text).unwrap();
        text.split_ascii_whitespace().map(|word| word.parse().unwrap()).collect::<Vec<u32>>()
    };
    assert_eq!(shown(&inner, &inner), [0, 990, 10]);
    assert_eq!(shown(&inner, &first), [0, 100990, 10]);
    assert_eq!(shown(&outer, &inner), [0, u32::MAX, 1000, 2000, u32::MAX, 1, 3000, u32::MAX, 1]);
    assert_eq!(shown(&first, &inner), [0, 0, u32::MAX]);
}

/// user_namespaces(7), "Defining user and group ID mappings", for each writer and each
/// kind of map.
#[test]
fn only_its_maker_and_those_with_the_capability_write_a_map_and_once() {
    let first = UserNs::FIRST;
    let try_map = |of, text: &[u8], prepare: &dyn Fn(&UserNs), as_: &dyn for<'a> Fn(&'a UserNs) -> [Writer<'a>; 2]| {
        let ns = made(&first, 1000);
        prepare(&ns);
        let [writer, opener] = as_(&ns);
        ns.write_map(of, text, &writer, &opener)
    };
    let nothing: &dyn Fn(&UserNs) = &|_| ();
    let deny: &dyn Fn(&UserNs) = &|ns| ns.write_setgroups(b"deny").unwrap();
    // The maker, from inside and from outside, maps itself and nobody else.
    fn inside(ns: &UserNs) -> [Writer<'_>; 2] {
        [writer(ns, 1000, ALL); 2]
    }
    fn outside(_: &UserNs) -> [Writer<'_>; 2] {
        [writer(&UserNs::FIRST, 1000, 0); 2]
    }
    for same in [&inside as &dyn for<'a> Fn(&'a UserNs) -> [Writer<'a>; 2], &outside] {
        assert_eq!(try_map(MapOf::Users, b"5 1000 1", nothing, same), Ok(()));
        for text in ["5 1001 1", "5 1000 2", "5 0 1", "5 1000 1\n6 1001 1"] {
            assert_eq!(try_map(MapOf::Users, text.as_bytes(), nothing, same), Err(EPERM), "{text}");
        }
        assert_eq!(try_map(MapOf::Groups, b"5 1000 1", nothing, same), Err(EPERM), "setgroups(2) is not given up");
        assert_eq!(try_map(MapOf::Groups, b"5 1000 1", deny, same), Ok(()));
        assert_eq!(try_map(MapOf::Projects, b"5 1000 1", nothing, same), Ok(()));
    }
    // Another user, one in it without the capability, and one in neither namespace.
    assert_eq!(try_map(MapOf::Users, b"0 1001 1", nothing, &|_| [writer(&UserNs::FIRST, 1001, 0); 2]), Err(EPERM));
    assert_eq!(try_map(MapOf::Users, b"0 1000 1", nothing, &|ns| [writer(ns, 1000, 0); 2]), Err(EPERM));
    let sibling = made(&first, 1000);
    assert_eq!(try_map(MapOf::Users, b"0 1000 1", nothing, &|_| [writer(&UserNs::FIRST, 5, 0); 2]), Err(EPERM));
    let ns = made(&first, 1000);
    let from_beside = writer(&sibling, 1000, ALL);
    assert_eq!(ns.write_map(MapOf::Users, b"0 1000 1", &from_beside, &from_beside), Err(EPERM));
    // A capability of the writer does not do for a descriptor that another opened, nor
    // the opener's for the writer.
    let (root, user) = (writer(&first, 0, ALL), writer(&first, 1000, 0));
    for pair in [[root, user], [user, root]] {
        assert_eq!(ns.write_map(MapOf::Users, b"0 5 10", &pair[0], &pair[1]), Err(EPERM));
    }
    // Any other map needs CAP_SETUID, and for the parent's user 0 CAP_SETFCAP too.
    let set = writer(&first, 5, bits(&[SYS_ADMIN, SETUID, SETGID]));
    assert_eq!(ns.write_map(MapOf::Users, b"0 0 10", &set, &set), Err(EPERM));
    let with_files = writer(&first, 5, bits(&[SYS_ADMIN, SETUID, SETFCAP]));
    assert_eq!(ns.write_map(MapOf::Users, b"0 0 10", &with_files, &with_files), Ok(()));
    assert_eq!(ns.write_map(MapOf::Users, b"0 0 10", &with_files, &with_files), Err(EPERM), "once only");
    assert_eq!(first.write_map(MapOf::Users, b"0 0 10", &root, &root), Err(EPERM));
}

#[test]
fn a_map_is_whole_or_refused() {
    let lines = |count: u32| (0..count).map(|at| alloc::format!("{at} {at} 1\n")).collect::<alloc::string::String>();
    for (text, answer) in [
        ("0 0 4294967295", Ok(1)), ("0 0 4294967296", Err(EINVAL)), ("4294967295 0 1", Err(EINVAL)),
        ("0 0 0", Err(EINVAL)), ("0 0", Err(EINVAL)), ("0 0 1 1", Err(EINVAL)), ("", Err(EINVAL)),
        ("0 0 1\n\n1 1 1", Err(EINVAL)), ("0 0 5\n4 9 1", Err(EINVAL)), ("0 0 5\n9 4 1", Err(EINVAL)),
        ("0 0 5\n5 5 1", Ok(2)), ("0x1 0 1", Err(EINVAL)), ("-1 0 1", Err(EINVAL)), ("a 0 1", Err(EINVAL)),
    ] {
        assert_eq!(parse(text.as_bytes()).map(|lines| lines.len()), answer, "{text:?}");
    }
    assert_eq!(parse(lines(340).as_bytes()).map(|lines| lines.len()), Ok(340));
    assert_eq!(parse(lines(341).as_bytes()).map(|lines| lines.len()), Err(EINVAL));
}

/// proc_pid_setgroups(5).
#[test]
fn setgroups_is_given_up_for_good_and_before_the_groups_are_mapped() {
    let ns = made(&UserNs::FIRST, 1000);
    assert!(!ns.may_setgroups(), "no group has an ID yet");
    assert_eq!(ns.write_setgroups(b"denied"), Err(EINVAL));
    assert_eq!((ns.write_setgroups(b"deny\n"), ns.write_setgroups(b"allow")), (Ok(()), Err(EPERM)));
    let below = made(&ns, 1000);
    assert_eq!((below.setgroups_text(), below.write_setgroups(b"allow")), ("deny\n", Err(EPERM)), "it is handed down");
    let mapped = made(&UserNs::FIRST, 0);
    let root = writer(&UserNs::FIRST, 0, ALL);
    mapped.write_map(MapOf::Groups, b"0 0 10", &root, &root).unwrap();
    assert!(mapped.may_setgroups());
    assert_eq!((mapped.write_setgroups(b"deny"), mapped.write_setgroups(b"allow")), (Err(EPERM), Ok(())));
    assert!(UserNs::FIRST.may_setgroups());
}
