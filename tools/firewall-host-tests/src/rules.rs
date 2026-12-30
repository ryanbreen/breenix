//! Which rules are taken, and what they decide.

use crate::errno::*;
use crate::expr::Reject;
use crate::nfnetlink::Holder;
use crate::ruleset::Hook;
use crate::run::Outcome;
use crate::support::*;
use crate::track::{Seen, ESTABLISHED, INVALID, NEW, RELATED};
use crate::wire::Writer;

fn seen(state: u32) -> Seen {
    Seen { state, entry: None }
}

const HOST: &str = "10.0.0.1";

#[test]
fn a_server_s_rules_decide_as_their_text_says() {
    let kernel = Kernel::server();
    let icmp = |kind: u8| [kind, 0, 0, 0, 0, 1, 0, 1];
    let refused = Outcome::Reject(Reject::Either(3));
    use Outcome::{Accept, Drop};
    // Packets from an address that no rule trusts.
    let far = "192.0.2.1";
    let cases = [
        ("loopback", ip(far, HOST, TCP, &tcp(1, 9, 2, 0, 0, 0)), LO, INVALID, Accept),
        ("known", ip(far, HOST, TCP, &tcp(1, 9, 16, 0, 0, 0)), ETH0, ESTABLISHED, Accept),
        ("related", ip(far, HOST, 1, &icmp(3)), ETH0, RELATED, Accept),
        ("invalid", ip(far, HOST, TCP, &tcp(1, 22, 1, 0, 0, 0)), ETH0, INVALID, Drop),
        ("ssh", ip(far, HOST, TCP, &tcp(1, 22, 2, 0, 0, 0)), ETH0, NEW, Accept),
        ("web", ip(far, HOST, TCP, &tcp(1, 443, 2, 0, 0, 0)), ETH0, NEW, Accept),
        ("range, first", ip(far, HOST, TCP, &tcp(1, 8000, 2, 0, 0, 0)), ETH0, NEW, Accept),
        ("range, last", ip(far, HOST, TCP, &tcp(1, 8100, 2, 0, 0, 0)), ETH0, NEW, Accept),
        ("after the range", ip(far, HOST, TCP, &tcp(1, 8101, 2, 0, 0, 0)), ETH0, NEW, Drop),
        ("between", ip(far, HOST, TCP, &tcp(1, 81, 2, 0, 0, 0)), ETH0, NEW, Drop),
        ("mail", ip(far, HOST, TCP, &tcp(1, 25, 2, 0, 0, 0)), ETH0, NEW, Outcome::Reject(Reject::Reset)),
        ("udp to a tcp port", ip(far, HOST, UDP, &udp(1, 22, 0)), ETH0, NEW, refused),
        ("udp, first", ip(far, HOST, UDP, &udp(1, 60000, 0)), ETH0, NEW, Accept),
        ("udp, before", ip(far, HOST, UDP, &udp(1, 59999, 0)), ETH0, NEW, refused),
        ("udp, last", ip(far, HOST, UDP, &udp(1, 61000, 0)), ETH0, NEW, Accept),
        ("trusted net", ip("10.255.255.255", HOST, TCP, &tcp(1, 9, 2, 0, 0, 0)), ETH0, NEW, Accept),
        ("after the net", ip("11.0.0.0", HOST, UDP, &udp(1, 9, 0)), ETH0, NEW, refused),
        ("trusted host", ip("192.168.1.5", HOST, UDP, &udp(1, 9, 0)), ETH0, NEW, Accept),
        ("beside it", ip("192.168.1.6", HOST, UDP, &udp(1, 9, 0)), ETH0, NEW, refused),
        ("echo", ip(far, HOST, 1, &icmp(8)), ETH0, NEW, Accept),
        ("another icmp", ip(far, HOST, 1, &icmp(13)), ETH0, NEW, refused),
        ("link-local", ip("fe80::1", "fe80::2", UDP, &udp(1, 9, 0)), ETH0, NEW, Accept),
        ("solicitation", ip("2001:db8::1", "fe80::2", 58, &icmp(135)), ETH0, NEW, Accept),
        ("another v6", ip("2001:db8::1", "fe80::2", UDP, &udp(1, 9, 0)), ETH0, NEW, refused),
        ("v6 to a v4 rule's type", ip("2001:db8::1", "fe80::2", 58, &icmp(8)), ETH0, NEW, refused),
        ("half a header", ip(far, HOST, TCP, &[0, 1]), ETH0, NEW, Drop),
    ];
    for (name, bytes, device, state, outcome) in cases {
        assert_eq!(kernel.run_seen(Hook::Input, &packet(&bytes, device), seen(state)).0, outcome, "{name}");
    }
    let logged = kernel.run_seen(Hook::Input, &packet(&ip("172.16.0.9", HOST, TCP, &tcp(1, 9, 2, 0, 0, 0)), ETH0), seen(NEW));
    assert_eq!(logged, (Accept, "x: IN=eth0 OUT= SRC=172.16.0.9 DST=10.0.0.1 LEN=40 TOS=0x00 PREC=0x00 TTL=64 ID=4660 DF PROTO=TCP SPT=1 DPT=9 WINDOW=8192 RES=0x00 SYN URGP=0 \n".into()));
    // Five at once, and then one each fifth of a second. One has passed.
    let echo = ip(far, HOST, 1, &icmp(8));
    let echoes = |count: usize| {
        (0..count).filter(|_| kernel.run_seen(Hook::Input, &packet(&echo, ETH0), seen(NEW)).0 == Accept).count()
    };
    assert_eq!(echoes(10), 4);
    kernel.now.set(kernel.now.get() + 400);
    assert_eq!(echoes(10), 2);
}

/// Compare the packet's first address byte, in a rule for IPv4.
fn from_net(out: &mut Writer, first: u8) {
    expr(out, "payload", |out| {
        out.u32(1, 1);
        out.u32(2, 1);
        out.u32(3, 12);
        out.u32(4, 1);
    });
    expr(out, "cmp", |out| {
        out.u32(1, 1);
        out.u32(2, 0);
        value(out, 3, &[first]);
    });
}

#[test]
fn chains_go_on_to_each_other_as_nft_8_says() {
    let kernel = Kernel::new();
    let rules = batch(&[
        table(1),
        chain(2, "late", Some((1, 10, false))),
        chain(3, "early", Some((1, 0, true))),
        chain(4, "a", None),
        chain(5, "b", None),
        rule(6, "late", |out| verdict(out, ACCEPT, None)),
        rule(7, "early", |out| verdict(out, JUMP, Some("a"))),
        rule(8, "early", |out| { from_net(out, 3); verdict(out, DROP, None) }),
        rule(9, "early", |out| { from_net(out, 4); verdict(out, DROP, None) }),
        rule(10, "a", |out| { from_net(out, 1); verdict(out, DROP, None) }),
        rule(11, "a", |out| { from_net(out, 2); verdict(out, GOTO, Some("b")) }),
        rule(12, "a", |out| { from_net(out, 3); verdict(out, -5, None) }),
        rule(13, "a", |out| { from_net(out, 4); verdict(out, ACCEPT, None) }),
        rule(14, "a", |out| { from_net(out, 2); verdict(out, DROP, None) }),
    ]);
    assert_eq!(kernel.faults(&rules), []);
    let run = |from: &str| kernel.run(Hook::Input, &packet(&ip(from, HOST, UDP, &udp(1, 2, 0)), ETH0));
    // A drop in a, a goto that does not come back to a, a return to early, an
    // accept that ends early but not late, and nothing.
    assert_eq!(["1.0.0.0", "2.0.0.0", "3.0.0.0", "4.0.0.0", "5.0.0.0"].map(run), {
        use Outcome::{Accept, Drop};
        [Drop, Accept, Drop, Accept, Accept]
    });
    // An accept is only its chain's: without the rule of late, its policy drops.
    assert_eq!(kernel.faults(&batch(&[message(8, 0, 1, 1, |out| { out.text(1, b"t"); out.text(2, b"late") })])), []);
    assert_eq!(run("4.0.0.0"), Outcome::Drop);
    // Output has no chain, and a table that sleeps has none either.
    assert_eq!(kernel.run(Hook::Output, &packet(&ip("1.0.0.0", HOST, UDP, &udp(1, 2, 0)), ETH0)), Outcome::Accept);
    assert_eq!(kernel.faults(&batch(&[message(0, 0, 1, 1, |out| { out.text(1, b"t"); out.u32(2, 1) })])), []);
    assert_eq!(run("1.0.0.0"), Outcome::Accept);
}

/// A chain on a hook that leads through `links`, each to the next.
fn links(count: usize) -> Vec<Vec<u8>> {
    let name = |at: usize| format!("c{at}");
    let mut list = vec![table(1), chain(2, "c0", Some((1, 0, true)))];
    list.extend((1..=count).map(|at| chain(3, &name(at), None)));
    list.extend((0..count).map(|at| rule(4 + at as u32, &name(at), |out| verdict(out, JUMP, Some(&name(at + 1))))));
    list
}

#[test]
fn no_way_goes_in_a_circle_or_too_deep() {
    assert_eq!(Kernel::new().faults(&batch(&links(15))), []);
    let deep = Kernel::new().faults(&batch(&links(16)));
    assert_eq!(deep, [(19, EMLINK, 0)]);
    let mut circle = links(2);
    circle.push(rule(50, "c2", |out| verdict(out, GOTO, Some("c1"))));
    assert_eq!(Kernel::new().faults(&batch(&circle)), [(50, EMLINK, 0)]);
    // A chain that goes to itself where no packet comes is Linux's to take too,
    // until a hook leads there.
    let mut alone = vec![table(1), chain(2, "c", None), rule(3, "c", |out| verdict(out, JUMP, Some("c")))];
    assert_eq!(Kernel::new().faults(&batch(&alone)), []);
    alone.extend([chain(4, "in", Some((1, 0, true))), rule(5, "in", |out| verdict(out, JUMP, Some("c")))]);
    assert_eq!(Kernel::new().faults(&batch(&alone)), [(5, EMLINK, 0)]);
}

/// Each chain goes to the next one many times, so that a few hundred rules would
/// keep a packet for hours.
#[test]
fn no_packet_meets_more_rules_than_there_is_time_for() {
    let mut list = links(15);
    for at in 0..15 {
        for _ in 0..20 {
            list.push(rule(100, &format!("c{at}"), |out| verdict(out, JUMP, Some(&format!("c{}", at + 1)))));
        }
    }
    let faults = Kernel::new().faults(&batch(&list));
    assert_eq!(faults[0], (100, EMLINK, 0));
}

#[test]
fn a_bad_expression_is_refused_as_linux_refuses_it() {
    let meta = |out: &mut Writer, key: u32, to: u32| expr(out, "meta", |out| { out.u32(2, key); out.u32(1, to) });
    let payload = |out: &mut Writer, base: u32, len: u32| {
        expr(out, "payload", |out| { out.u32(1, 1); out.u32(2, base); out.u32(3, 0); out.u32(4, len) })
    };
    let cmp = |out: &mut Writer, from: u32, op: u32, bytes: &[u8]| {
        expr(out, "cmp", |out| { out.u32(1, from); out.u32(2, op); value(out, 3, bytes) })
    };
    let limit = |out: &mut Writer, rate: u64, unit: u64| expr(out, "limit", |out| { out.u64(1, rate); out.u64(2, unit) });
    type Case<'a> = (&'a str, i32, &'a dyn Fn(&mut Writer));
    let cases: [Case; 22] = [
        ("a module that is not there", ENOENT, &|out| expr(out, "quota", |out| out.u64(1, 5))),
        ("a name that is none", ENOENT, &|out| expr(out, "nonsense", |_| ())),
        ("a translation where none is", EOPNOTSUPP, &|out| expr(out, "masq", |_| ())),
        ("a register that nothing set", ENODATA, &|out| cmp(out, 1, 0, &[1])),
        ("a register that is none", ERANGE, &|out| meta(out, 16, 99)),
        ("the verdict's register", EINVAL, &|out| meta(out, 16, 0)),
        ("a comparison that is none", EINVAL, &|out| { meta(out, 16, 1); cmp(out, 1, 9, &[1]) }),
        ("a value longer than a register", EOVERFLOW, &|out| { meta(out, 6, 1); cmp(out, 1, 0, &[0; 17]) }),
        ("a value of more than was set", ENODATA, &|out| { meta(out, 16, 1); cmp(out, 1, 0, &[0; 8]) }),
        ("the mark", EOPNOTSUPP, &|out| meta(out, 3, 1)),
        ("the link's header", EOPNOTSUPP, &|out| payload(out, 0, 4)),
        ("nothing of a header", EINVAL, &|out| payload(out, 1, 0)),
        ("too much of a header", ERANGE, &|out| payload(out, 1, 65)),
        ("a verdict that is none", EINVAL, &|out| verdict(out, 77, None)),
        ("a verdict of the kernel alone", EINVAL, &|out| verdict(out, 3, None)),
        ("a chain that is not there", ENOENT, &|out| verdict(out, JUMP, Some("missing"))),
        ("a chain on a hook", EOPNOTSUPP, &|out| verdict(out, JUMP, Some("in"))),
        ("a set that is not there", ENOENT, &|out| { meta(out, 16, 1); expr(out, "lookup", |out| { out.text(1, b"s"); out.u32(2, 1) }) }),
        ("no rate", EINVAL, &|out| limit(out, 0, 1)),
        ("a rate past counting", EOVERFLOW, &|out| limit(out, 1, u64::MAX)),
        ("a rejection that is none", EINVAL, &|out| expr(out, "reject", |out| { out.u32(1, 9); out.attribute(2, &[0]) })),
        ("no name", EINVAL, &|out| { let element = out.nest(1); out.end(element) }),
    ];
    let base = [table(1), chain(2, "in", Some((1, 0, true)))];
    for (name, errno, write) in cases {
        let faults = Kernel::new().faults(&batch(&[&base[..], &[rule(3, "in", |out| write(out))]].concat()));
        let [(3, fault, _)] = faults[..] else { panic!("{name}: {faults:?}") };
        assert_eq!(fault, errno, "{name}");
    }
}

/// A set of table t with this kind of key, 4 bytes long.
fn set(name: &str, flags: u32, size: u32, timeout: u64) -> Vec<u8> {
    message(9, CREATE, 3, 1, |out| {
        out.text(1, b"t");
        out.text(2, name.as_bytes());
        out.u32(10, 1);
        out.u32(3, flags);
        out.u32(4, 7);
        out.u32(5, 4);
        if size != 0 {
            let about = out.nest(9);
            out.u32(1, size);
            out.end(about);
        }
        if timeout != 0 {
            out.u64(11, timeout);
        }
    })
}

/// Elements for, or to take from, a set: the last byte of each, whether it is
/// the end of an interval, and its milliseconds.
fn elements(kind: u8, name: &str, list: &[(u8, bool, u64)]) -> Vec<u8> {
    let list: Vec<_> = list.iter().map(|&(last, end, timeout)| (Some(last), end, timeout, 0)).collect();
    whole_elements(kind, name, &list)
}

/// The same with how long each still stays, and without a byte the one for every
/// other key.
fn whole_elements(kind: u8, name: &str, list: &[Item]) -> Vec<u8> {
    message(kind, if kind == 12 { CREATE } else { 0 }, 5, 1, |out| {
        out.text(1, b"t");
        out.text(2, name.as_bytes());
        let nest = out.nest(3);
        for &(last, end, timeout, expires) in list {
            let element = out.nest(1);
            match last {
                Some(last) => value(out, 1, &[10, 0, 0, last]),
                None => out.u32(3, 2),
            }
            if end {
                out.u32(3, 1);
            }
            if timeout != 0 {
                out.u64(4, timeout);
            }
            if expires != 0 {
                out.u64(5, expires);
            }
            out.end(element);
        }
        out.end(nest);
    })
}

type Item = (Option<u8>, bool, u64, u64);

/// What a list, or an event, has of elements.
fn items(said: &[Said]) -> Vec<Item> {
    let mut list = Vec::new();
    for Said { body, .. } in said.iter().filter(|said| said.kind & 0xff == 12) {
        for (_, elements) in attributes(&body[4..]).iter().filter(|(kind, _)| *kind == 3) {
            for (_, item) in attributes(elements) {
                let item = attributes(&item);
                let find = |kind: u16| item.iter().find(|(other, _)| *other == kind).map(|(_, data)| &data[..]);
                let time = |kind| find(kind).map_or(0, |data| u64::from_be_bytes(data.try_into().unwrap()));
                list.push((find(1).map(|key| key[7]), find(3) == Some(&[0, 0, 0, 1]), time(4), time(5)));
            }
        }
    }
    list
}

fn listed(kernel: &Kernel) -> Vec<Item> {
    let request = message(13, 0x300, 0, 1, |out| { out.text(1, b"t"); out.text(2, b"s") });
    items(&kernel.list(&request, 16384).0)
}

/// Drop what comes from an address of a set.
fn from_set(name: &str) -> Vec<u8> {
    rule(7, "in", |out| {
        expr(out, "payload", |out| { out.u32(1, 1); out.u32(2, 1); out.u32(3, 12); out.u32(4, 4) });
        expr(out, "lookup", |out| { out.text(1, name.as_bytes()); out.u32(2, 1) });
        verdict(out, DROP, None);
    })
}

fn dropped(kernel: &Kernel) -> Vec<u8> {
    let from = |last: &u8| ip(&format!("10.0.0.{last}"), HOST, UDP, &udp(1, 2, 0));
    (0..=255).filter(|last| kernel.run(Hook::Input, &packet(&from(last), ETH0)) == Outcome::Drop).collect()
}

const INTERVAL: u32 = 4;
const TIMEOUT: u32 = 16;

fn with_set(set: Vec<u8>) -> Kernel {
    let kernel = Kernel::new();
    assert_eq!(kernel.faults(&batch(&[table(1), chain(2, "in", Some((1, 0, true))), set, from_set("s")])), []);
    kernel
}

#[test]
fn sets_change_under_their_rules() {
    let kernel = with_set(set("s", 0, 3, 0));
    let change = |kind, list: &[(u8, bool, u64)]| kernel.faults(&batch(&[elements(kind, "s", list)]));
    assert_eq!(change(12, &[(9, false, 0), (3, false, 0), (9, false, 0)]), []);
    assert_eq!(dropped(&kernel), [3, 9]);
    assert_eq!(change(14, &[(9, false, 0), (77, false, 0)])[0].1, ENOENT);
    assert_eq!(dropped(&kernel), [3, 9]);
    assert_eq!(change(14, &[(9, false, 0)]), []);
    // It has room for three.
    assert_eq!(change(12, &[(1, false, 0), (2, false, 0), (4, false, 0)])[0].1, ENFILE);
    assert_eq!(dropped(&kernel), [3]);
    // While a rule looks into it, it stays.
    let gone = message(11, 0, 1, 1, |out| { out.text(1, b"t"); out.text(2, b"s") });
    assert_eq!(kernel.faults(&batch(&[gone]))[0].1, EBUSY);
}

#[test]
fn intervals_hold_what_is_in_them_and_never_overlap() {
    let kernel = with_set(set("s", INTERVAL, 0, 0));
    let change = |kind, list: &[(u8, bool, u64)]| kernel.faults(&batch(&[elements(kind, "s", list)]));
    assert_eq!(change(12, &[(10, false, 0), (13, true, 0), (20, false, 0), (21, true, 0)]), []);
    assert_eq!(dropped(&kernel), [10, 11, 12, 20]);
    // One right after another one shares its place.
    assert_eq!(change(12, &[(13, false, 0), (15, true, 0)]), []);
    assert_eq!(dropped(&kernel), [10, 11, 12, 13, 14, 20]);
    for overlap in [[(11, false, 0), (12, true, 0)], [(8, false, 0), (11, true, 0)], [(8, false, 0), (30, true, 0)]] {
        assert_eq!(change(12, &overlap).first().map(|fault| fault.1), Some(EEXIST), "{overlap:?}");
    }
    assert_eq!(change(14, &[(10, false, 0), (13, true, 0)]), []);
    assert_eq!(dropped(&kernel), [13, 14, 20]);
}

#[test]
fn an_element_leaves_when_its_time_is_over() {
    let kernel = with_set(set("s", TIMEOUT, 0, 500));
    let change = |kind, list: &[(u8, bool, u64)]| kernel.faults(&batch(&[elements(kind, "s", list)]));
    assert_eq!(change(12, &[(1, false, 0), (2, false, 2000)]), []);
    let start = kernel.now.get();
    assert_eq!(dropped(&kernel), [1, 2]);
    kernel.now.set(start + 501);
    assert_eq!(dropped(&kernel), [2]);
    assert_eq!(change(14, &[(1, false, 0)])[0].1, ENOENT);
    assert_eq!(change(12, &[(3, false, 0)]), []);
    kernel.now.set(start + 2001);
    assert_eq!(dropped(&kernel), []);
    assert_eq!(kernel.current().tables.len(), 1);
}

/// rules.sh has nft and Linux go through the same.
#[test]
fn an_interval_leaves_whole_and_so_does_the_one_for_every_key() {
    let mut kernel = with_set(set("s", INTERVAL | TIMEOUT, 0, 0));
    kernel.heard = true;
    let change = |list: &[Item]| kernel.faults(&batch(&[whole_elements(12, "s", list)]));
    let end = |last| (Some(last), true, 0, 0);
    assert_eq!(change(&[(Some(10), false, 0, 0), end(21), (Some(30), false, 1000, 0), end(41), (None, false, 1000, 0)]), []);
    assert_eq!(dropped(&kernel).len(), 256);
    kernel.now.set(kernel.now.get() + 1000);
    // Nobody finds what is over, whether or not a change has come since.
    let there = [end(21), (Some(10), false, 0, 0)];
    assert_eq!((listed(&kernel), dropped(&kernel)), (there.to_vec(), (10..=20).collect()));
    let one = |last, flags| {
        message(13, 0, 6, 1, |out| {
            out.text(1, b"t");
            out.text(2, b"s");
            let nest = out.nest(3);
            let element = out.nest(1);
            if flags != 2 {
                value(out, 1, &[10, 0, 0, last]);
            }
            out.u32(3, flags);
            out.end(element);
            out.end(nest);
        })
    };
    for (last, flags) in [(35, 0), (41, 1), (0, 2)] {
        assert_eq!(kernel.faults(&one(last, flags)).first().map(|fault| fault.1), Some(ENOENT), "{last}");
    }
    assert_eq!(change(&[(Some(50), false, 0, 0), end(61)]), []);
    assert_eq!(change(&[(Some(35), false, 0, 0), end(43)]), []);
    assert_eq!(dropped(&kernel), (10..=20).chain(35..=42).chain(50..=60).collect::<Vec<u8>>());
}

#[test]
fn what_is_over_counts_for_nothing() {
    // Its size has room for two.
    let kernel = with_set(set("s", INTERVAL | TIMEOUT, 2, 1000));
    let change = |list: &[(u8, bool, u64)]| kernel.faults(&batch(&[elements(12, "s", list)]));
    assert_eq!(change(&[(1, false, 0), (3, true, 0), (5, false, 0), (7, true, 0)]), []);
    assert_eq!(change(&[(9, false, 0), (10, true, 0)])[0].1, ENFILE);
    kernel.now.set(kernel.now.get() + 1000);
    assert_eq!(change(&[(9, false, 0), (10, true, 0), (12, false, 0), (13, true, 0)]), []);
    assert_eq!(dropped(&kernel), [9, 12]);
    // A chain that only such an element goes to is free. Linux holds it still.
    let map = message(9, CREATE, 3, 1, |out| {
        out.text(1, b"t");
        out.text(2, b"m");
        out.u32(10, 2);
        out.u32(3, 8 | TIMEOUT);
        out.u32(4, 7);
        out.u32(5, 4);
        out.u32(6, 0xffff_ff00);
    });
    let to = message(12, CREATE, 4, 1, |out| {
        out.text(1, b"t");
        out.text(2, b"m");
        let nest = out.nest(3);
        let element = out.nest(1);
        value(out, 1, &[1; 4]);
        let data = out.nest(2);
        let verdict = out.nest(2);
        out.u32(1, JUMP as u32);
        out.text(2, b"c");
        out.end(verdict);
        out.end(data);
        out.u64(4, 1000);
        out.end(element);
        out.end(nest);
    });
    let gone = batch(&[message(5, 0, 9, 1, |out| { out.text(1, b"t"); out.text(3, b"c") })]);
    assert_eq!(kernel.faults(&batch(&[chain(2, "c", None), map, to])), []);
    assert_eq!(kernel.faults(&gone)[0].1, EBUSY);
    kernel.now.set(kernel.now.get() + 1000);
    assert_eq!(kernel.faults(&gone), []);
}

/// As Linux does, by experiment. rules.sh has the same.
#[test]
fn what_is_added_again_stays_as_long_as_it_says_now() {
    let mut kernel = with_set(set("s", TIMEOUT, 0, 5000));
    kernel.heard = true;
    let add = |item: Item| {
        let reply = kernel.send(&batch(&[whole_elements(12, "s", &[item])]));
        items(&reply.told.unwrap_or(Ok(Vec::new())).unwrap().iter().flat_map(|data| said(data)).collect::<Vec<_>>())
    };
    for key in [Some(1), None] {
        let told = |timeout, expires| vec![(key, false, timeout, expires)];
        // The time that the set gives to all is not told of each.
        assert_eq!(add((key, false, 0, 0)), told(0, 5000));
        kernel.now.set(kernel.now.get() + 1000);
        let before = kernel.current().generation;
        assert_eq!((add((key, false, 5000, 0)), kernel.current().generation), (vec![], before));
        assert_eq!(add((key, false, 5000, 3000)), told(0, 3000));
        assert_eq!(add((key, false, 9000, 0)), told(9000, 9000));
        assert_eq!(listed(&kernel), told(9000, 9000));
        // It cannot stay longer than such a one does.
        assert_eq!(kernel.faults(&batch(&[whole_elements(12, "s", &[(key, false, 9000, 9001)])]))[0].1, ERANGE);
        assert_eq!(kernel.faults(&batch(&[whole_elements(14, "s", &[(key, false, 0, 0)])])), []);
    }
    // Of two in a message the later one.
    assert_eq!(kernel.faults(&batch(&[elements(12, "s", &[(3, false, 700), (3, false, 900)])])), []);
    assert_eq!(listed(&kernel), [(Some(3), false, 900, 900)]);
    // The same for a set, which keeps what it is.
    assert_eq!(kernel.faults(&batch(&[set("s", TIMEOUT, 1, 0)])), []);
    assert_eq!(kernel.faults(&batch(&[whole_elements(12, "s", &[(Some(4), false, 0, 10)])]))[0].1, EOPNOTSUPP);
    assert_eq!(kernel.faults(&batch(&[elements(12, "s", &[(4, false, 0)])]))[0].1, ENFILE);
    assert_eq!(kernel.faults(&batch(&[elements(12, "s", &[(3, false, 0)])])), []);
    assert_eq!(listed(&kernel), [(Some(3), false, 0, 0)]);
}
