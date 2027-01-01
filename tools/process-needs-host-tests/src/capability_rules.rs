//! The rules of capabilities(7) (`kernel/src/process/capability.rs`), each against the page's
//! own formula, and then all of them together: no order of calls gains a capability that the
//! rules do not give.
use crate::capability::{holds, Capabilities, Exec, FileCapabilities, Request, Request::*, Sets, ALL, KILL, SETPCAP};
use crate::errno::{EINVAL, EPERM};

const NOROOT: u8 = 1;
const NO_SETUID_FIXUP: u8 = 1 << 2;
const KEEP_CAPS: u8 = 1 << 4;
const NO_RAISE: u8 = 1 << 6;

/// Three capabilities stand for all: SETPCAP, which some rules ask for, and two others.
const FEW: [u32; 3] = [KILL, SETPCAP, 21];

fn bits(few: u64) -> u64 {
    FEW.iter().enumerate().fold(0, |all, (at, &cap)| if few & 1 << at != 0 { all | 1 << cap } else { all })
}

fn sets(effective: u64, permitted: u64, inheritable: u64) -> Sets {
    Sets { effective, permitted, inheritable }
}

fn ask(from: Capabilities, request: Request) -> Result<Capabilities, i32> {
    from.answer(request).map(|(_, new)| new)
}

/// A thread with these sets and securebits, made by the calls alone. None for sets that
/// no thread can have.
fn make([effective, permitted, inheritable, bounding, ambient]: [u64; 5], secure: u8) -> Option<Capabilities> {
    if effective & !permitted != 0 || ambient & !(permitted & inheritable) != 0 {
        return None;
    }
    let mut made = Capabilities::ROOT.set(sets(ALL, ALL, inheritable)).unwrap();
    for cap in 0..=40 {
        if bounding & 1 << cap == 0 {
            made = ask(made, BoundingDrop(Some(cap))).unwrap();
        }
        if ambient & 1 << cap != 0 {
            made = ask(made, AmbientRaise(cap)).unwrap();
        }
    }
    made = ask(made, SetSecurebits(Some(secure))).unwrap();
    Some(made.set(sets(effective, permitted, inheritable)).unwrap())
}

fn all(from: &Capabilities) -> [u64; 5] {
    let Sets { effective, permitted, inheritable } = from.sets();
    [effective, permitted, inheritable, from.bounding(), from.ambient()]
}

/// Each combination of the five sets over `FEW`.
fn every(mut check: impl FnMut([u64; 5])) {
    for word in 0..1u64 << 15 {
        check([0, 3, 6, 9, 12].map(|at| bits(word >> at & 7)));
    }
}

/// "Transformation of capabilities during execve()", with the file sets that "Capabilities and
/// execution of programs by root" gives a file without capabilities.
#[test]
fn an_exec_follows_the_formula() {
    every(|old| {
        for secure in [0, NOROOT, KEEP_CAPS] {
            let Some(from) = make(old, secure) else { return };
            let [_, permitted, inheritable, bounding, ambient] = old;
            for flags in 0..16 {
                let [root, effective_root, set_id, confined] = [1, 2, 4, 8].map(|bit| flags & bit != 0);
                let exec = Exec { real_root: root, effective_root, set_id, confined, file: None };
                let special = secure != NOROOT;
                let file = if special && (root || effective_root) { ALL } else { 0 };
                let new_ambient = if set_id { 0 } else { ambient };
                let mut new = (inheritable & file) | (file & bounding) | new_ambient;
                if confined {
                    new &= permitted;
                }
                let effective = if special && effective_root { new } else { new_ambient };
                let ran = from.after_exec(exec);
                assert_eq!(all(&ran), [effective, new, inheritable, bounding, new_ambient], "{old:x?} {exec:?}");
                assert_eq!(ran.answer(GetKeepCaps).unwrap().0, 0);
            }
        }
    });
}

/// What Linux 6.12 made of an exec of a file with capabilities, of CAP_NET_BIND_SERVICE
/// and CAP_NET_ADMIN (0x1400) in most, by user 1000 and by root.
#[test]
fn an_exec_of_a_file_with_capabilities_gives_what_linux_gives() {
    const NET: u64 = 0x1400;
    let file = |permitted, inheritable, effective| Some(FileCapabilities { permitted, inheritable, effective, root: 0 });
    let user = Exec { real_root: false, effective_root: false, set_id: false, confined: false, file: file(NET, 0, true) };
    let root = Exec { real_root: true, effective_root: true, ..user };
    let without = ALL & !(1 << 12);
    let of_user = |bounding| make([0, 0, 0, bounding, 0], 0).unwrap();
    let inherits = make([NET, NET, NET, ALL, 0], 0).unwrap();
    let ambient = make([0x20, 0x20, 0x20, ALL, 0x20], 0).unwrap();
    let of_root = |bounding, secure| make([ALL, ALL, 0, bounding, 0], secure).unwrap();
    for (from, exec, ran) in [
        (of_user(ALL), user, Some([NET, NET, 0])),
        (of_user(ALL), Exec { file: file(NET, 0, false), ..user }, Some([0, NET, 0])),
        (of_user(without), user, None),
        (of_user(without), Exec { confined: true, ..user }, None),
        (of_user(without), Exec { file: file(NET, 0, false), ..user }, Some([0, 0x400, 0])),
        (of_user(ALL), Exec { confined: true, ..user }, Some([0, 0, 0])),
        (inherits, Exec { file: file(0, NET, true), ..user }, Some([NET, NET, 0])),
        (inherits, Exec { file: file(0, NET, false), ..user }, Some([0, NET, 0])),
        (of_user(ALL), Exec { file: file(0, NET, true), ..user }, Some([0, 0, 0])),
        (ambient, Exec { file: file(0, 0, false), ..user }, Some([0, 0, 0])),
        (ambient, user, Some([NET, NET, 0])),
        // Root's programs have each capability, and a set-user-ID-root one of a user its own.
        (of_root(ALL, 0), root, Some([ALL, ALL, 0])),
        (of_root(without, 0), root, None),
        (of_root(ALL, NOROOT), root, Some([NET, NET, 0])),
        (of_root(without, NOROOT), Exec { file: file(NET, 0, false), ..root }, Some([0, 0x400, 0])),
        (of_user(ALL), Exec { effective_root: true, set_id: true, ..user }, Some([NET, NET, 0])),
        (of_root(ALL, 0), Exec { effective_root: false, set_id: true, ..root }, Some([ALL, ALL, 0])),
    ] {
        let found = from.may_exec(exec.file).then(|| from.after_exec(exec)).map(|now| {
            let [effective, permitted, _, _, ambient] = all(&now);
            [effective, permitted, ambient]
        });
        assert_eq!(found, ran, "{from:x?} {exec:x?}");
    }
}

/// The values that Linux 6.12 took and gave back.
#[test]
fn the_value_of_a_file_is_read_and_written_as_linux_does() {
    let mut value = [1, 0, 0, 2, 0, 0x14, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0xe8, 3, 0, 0];
    let mut out = [0; FileCapabilities::LONGEST];
    let parsed = FileCapabilities::parse(&value[..20]).unwrap();
    assert_eq!(parsed, FileCapabilities { permitted: 1 << 32 | 0x1400, inheritable: 0, effective: true, root: 0 });
    assert_eq!(parsed.encode(&mut out), 20);
    assert_eq!(out[..20], value[..20]);
    assert_eq!(FileCapabilities::parse(&value), None);
    value[3] = 3;
    let parsed = FileCapabilities::parse(&value).unwrap();
    assert_eq!((parsed.root, parsed.encode(&mut out), out), (1000, 24, value));
    // Version 1, version 4, an unknown flag, and too few bytes.
    for (at, byte) in [(3, 1), (3, 4), (0, 2)] {
        let mut bad = value;
        bad[at] = byte;
        assert_eq!(FileCapabilities::parse(&bad), None);
    }
    assert_eq!(FileCapabilities::parse(&value[..20]), None);
    assert_eq!(FileCapabilities::parse(b""), None);
}

/// "Effect of user ID changes on capabilities", for each change of three IDs between root
/// and a user.
#[test]
fn a_change_of_ids_follows_the_page() {
    let ids = |word: u32| [1, 2, 4].map(|bit| word & bit != 0);
    every(|old| {
        for secure in [0, KEEP_CAPS, NO_SETUID_FIXUP, NO_SETUID_FIXUP | KEEP_CAPS] {
            let Some(from) = make(old, secure) else { return };
            for (before, after) in (0..8).flat_map(|before| (0..8).map(move |after| (before, after))) {
                let [mut effective, mut permitted, inheritable, bounding, mut ambient] = old;
                if secure & NO_SETUID_FIXUP == 0 {
                    if before != 0 && after == 0 {
                        ambient = 0;
                        if secure & KEEP_CAPS == 0 {
                            (effective, permitted) = (0, 0);
                        }
                    }
                    match (before & 2 != 0, after & 2 != 0) {
                        (true, false) => effective = 0,
                        (false, true) => effective = permitted,
                        _ => (),
                    }
                }
                let new = from.after_ids(ids(before), ids(after));
                assert_eq!(all(&new), [effective, permitted, inheritable, bounding, ambient], "{old:x?} {before} {after}");
            }
        }
    });
}

/// "Programmatically adjusting capability sets", and what capset(2) does to the ambient set.
#[test]
fn capset_follows_the_page() {
    every(|old| {
        let Some(from) = make(old, 0) else { return };
        let [effective, permitted, inheritable, bounding, ambient] = old;
        for word in 0..1u64 << 9 {
            let [new_effective, new_permitted, new_inheritable] = [0, 3, 6].map(|at| bits(word >> at & 7));
            let within = |set: u64, limit: u64| set & !limit == 0;
            let may = (effective & 1 << SETPCAP != 0 || within(new_inheritable, inheritable | permitted))
                && within(new_inheritable, inheritable | bounding)
                && within(new_permitted, permitted)
                && within(new_effective, new_permitted);
            // Bits past the last capability count for nothing.
            let new = from.set(sets(new_effective | 1 << 41, new_permitted | 1 << 63, new_inheritable | 1 << 50));
            let want = [new_effective, new_permitted, new_inheritable, bounding, ambient & new_permitted & new_inheritable];
            assert_eq!(new.as_ref().map(all), if may { Ok(want) } else { Err(&EPERM) }.map_err(|e| e), "{old:x?}");
        }
    });
}

/// PR_CAPBSET_DROP and PR_SET_SECUREBITS take CAP_SETPCAP, a drop is for good, and
/// PR_CAP_AMBIENT_RAISE takes the capability in the permitted and the inheritable set.
#[test]
fn prctl_changes_only_what_it_names() {
    let root = Capabilities::ROOT;
    let plain = root.set(sets(1 << KILL, ALL, 1 << KILL)).unwrap();
    for request in [BoundingDrop(Some(0)), BoundingDrop(None), SetSecurebits(Some(0)), SetSecurebits(None)] {
        assert_eq!(ask(plain, request), Err(EPERM), "{request:?} without CAP_SETPCAP");
    }
    assert_eq!([BoundingDrop(None), SetSecurebits(None)].map(|request| ask(root, request)), [Err(EINVAL); 2]);
    let dropped = ask(root, BoundingDrop(Some(KILL))).unwrap();
    assert_eq!(all(&dropped), [ALL, ALL, 0, ALL & !(1 << KILL), 0]);
    assert_eq!([KILL, SETPCAP].map(|cap| dropped.answer(BoundingRead(cap)).unwrap().0), [0, 1]);
    assert_eq!(dropped.set(sets(ALL, ALL, 1 << KILL)), Err(EPERM), "no longer inheritable");

    assert_eq!(ask(root, AmbientRaise(KILL)), Err(EPERM), "permitted, and not inheritable");
    let raised = ask(plain, AmbientRaise(KILL)).unwrap();
    assert_eq!([KILL, 0].map(|cap| raised.answer(AmbientIsSet(cap)).unwrap().0), [1, 0]);
    assert_eq!(ask(raised, AmbientLower(KILL)), Ok(plain));
    assert_eq!(ask(raised, AmbientClear), Ok(plain));
    assert_eq!(ask(raised, AmbientLower(0)), Ok(raised));
    let kept_down = ask(root.set(sets(ALL, ALL, ALL)).unwrap(), SetSecurebits(Some(NO_RAISE))).unwrap();
    assert_eq!(ask(kept_down, AmbientRaise(KILL)), Err(EPERM));
}

/// The securebits: a lock and what it locks stay, for PR_SET_KEEPCAPS too.
#[test]
fn a_locked_securebit_stays() {
    for old in 0..=255u8 {
        let from = ask(Capabilities::ROOT, SetSecurebits(Some(old))).unwrap();
        assert_eq!(from.answer(GetSecurebits).unwrap().0, u64::from(old));
        for new in 0..=255u8 {
            let may = [0, 2, 4, 6].iter().all(|&at| old >> at & 2 == 0 || old >> at & 3 == new >> at & 3);
            let now = ask(from, SetSecurebits(Some(new)));
            assert_eq!(now.map(|now| now.answer(GetSecurebits).unwrap().0), if may { Ok(u64::from(new)) } else { Err(EPERM) });
        }
        for keep in [false, true] {
            let now = ask(from, SetKeepCaps(keep)).map(|now| now.answer(GetKeepCaps).unwrap().0);
            assert_eq!(now, if old & KEEP_CAPS << 1 != 0 { Err(EPERM) } else { Ok(keep.into()) });
        }
    }
}

/// Long walks of every call in any order: the sets keep the page's invariants, the bounding
/// set never grows, the permitted set grows by an exec alone and then only by what root's
/// rule or a set-ID program gives, and under no_new_privs it never grows.
#[test]
fn no_order_of_calls_gains_a_capability() {
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut random = |below: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % below
    };
    for walk in 0..4000 {
        let confined = walk % 2 == 0;
        let mut ids = [0u32; 3];
        let mut now = Capabilities::ROOT;
        for _ in 0..60 {
            let before = now;
            let cap = FEW[random(3) as usize];
            let mut by_exec = false;
            match random(9) {
                0 => {
                    let [e, p, i] = [bits(random(8)), bits(random(8)), bits(random(8))];
                    now = now.set(sets(e, p, i)).unwrap_or(now);
                }
                1 => now = ask(now, BoundingDrop(Some(cap))).unwrap_or(now),
                2 => now = ask(now, SetSecurebits(Some(random(256) as u8))).unwrap_or(now),
                3 => now = ask(now, SetKeepCaps(random(2) == 1)).unwrap_or(now),
                4 | 5 => now = ask(now, AmbientRaise(cap)).unwrap_or(now),
                6 => now = ask(now, AmbientLower(cap)).unwrap_or(now),
                7 => {
                    // Without CAP_SETUID a thread moves among the IDs that it has.
                    let pick = |random: &mut dyn FnMut(u64) -> u64| match holds(now.effective(), 7) {
                        true => [0, 1000][random(2) as usize],
                        false => ids[random(3) as usize],
                    };
                    let new = [pick(&mut random), pick(&mut random), pick(&mut random)];
                    now = now.after_ids(ids.map(|id| id == 0), new.map(|id| id == 0));
                    ids = new;
                }
                _ => {
                    // A set-user-ID-root program now and then, which no_new_privs makes a plain one.
                    let set_id = !confined && random(4) == 0;
                    let effective = if set_id { 0 } else { ids[1] };
                    now = now.after_exec(Exec { real_root: ids[0] == 0, effective_root: effective == 0, set_id, confined, file: None });
                    ids = [ids[0], effective, effective];
                    by_exec = true;
                }
            }
            let [effective, permitted, inheritable, bounding, ambient] = all(&now);
            assert_eq!((effective & !permitted, ambient & !(permitted & inheritable)), (0, 0));
            assert_eq!(bounding & !before.bounding(), 0);
            let gained = permitted & !before.permitted();
            assert!(gained == 0 || (by_exec && !confined && ids.contains(&0)));
            assert_eq!(gained & !(bounding | inheritable), 0);
        }
    }
}
