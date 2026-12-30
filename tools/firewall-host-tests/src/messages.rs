//! nftables' messages: what Debian's nft sends and what it is told.

use crate::damage::Random;
use crate::errno::*;
use crate::nfnetlink::{answer, Asker, Holder};
use crate::support::*;

/// A request for a list, of a set if there is one.
fn request(kind: u8, table: Option<&str>, set: Option<&str>) -> Vec<u8> {
    message(kind, 0x300, 0, if table.is_some() { 1 } else { 0 }, |out| {
        table.map(|name| out.text(1, name.as_bytes()));
        set.map(|name| out.text(2, name.as_bytes()));
    })
}

/// A message's attributes without the ones that nft does not read: what uses a
/// thing, how many a set has, and in what kind of memory. The handle of a table
/// counts the tables of the machine, and time goes on.
fn comparable(said: &[Said]) -> Vec<(u16, Vec<(u16, Vec<u8>)>)> {
    let mut list = Vec::new();
    for Said { kind, body, .. } in said {
        let mut all = attributes(&body[4..]);
        match kind & 0xff {
            0 => all.retain(|(kind, _)| !matches!(kind, 3 | 4)),
            3 => all.retain(|(kind, _)| *kind != 6),
            9 => all.retain(|(kind, _)| *kind < 17),
            12 => {
                let Some((_, elements)) = all.iter_mut().find(|(kind, _)| *kind == 3) else { continue };
                // The time that an element has left is its attribute 5.
                let items: Vec<_> = attributes(elements).iter().map(|(_, item)| attributes(item)).collect();
                *elements = format!("{:?}", items.iter().map(|item| item.iter().filter(|(kind, _)| *kind != 5).collect::<Vec<_>>()).collect::<Vec<_>>()).into_bytes();
                if items.is_empty() {
                    continue;
                }
            }
            _ => {}
        }
        all.sort();
        list.push((*kind, all));
    }
    list
}

#[test]
fn a_server_s_rules_are_listed_as_linux_lists_them() {
    let kernel = Kernel::server();
    let mut all = Vec::new();
    for kind in [1, 4, 10] {
        all.extend(kernel.list(&request(kind, None, None), 16384).0);
    }
    for set in ["trusted", "seen", "__set0", "__set1"] {
        all.extend(kernel.list(&request(13, Some("filter"), Some(set)), 16384).0);
    }
    all.extend(kernel.list(&request(7, None, None), 16384).0);
    let (ours, linux) = (comparable(&all), comparable(&said(SERVER_LIST)));
    for (ours, linux) in ours.iter().zip(&linux) {
        assert_eq!(ours, linux);
    }
    assert_eq!(ours.len(), linux.len());
}

#[test]
fn a_list_in_small_pieces_is_the_same_list() {
    let kernel = Kernel::server();
    let (whole, once) = kernel.list(&request(7, None, None), 16384);
    let (pieces, often) = kernel.list(&request(7, None, None), 512);
    assert_eq!((once, whole), (1, pieces));
    assert!(often > 5);
}

#[test]
fn what_is_sent_and_listed_can_be_sent_again() {
    // Loading the same file twice is what a server does on each change of it.
    let kernel = Kernel::server();
    let first = kernel.list(&request(7, None, None), 16384).0;
    assert_eq!(kernel.faults(SERVER), []);
    let second = kernel.list(&request(7, None, None), 16384).0;
    assert_eq!(comparable(&first), comparable(&second));
    assert_eq!(kernel.current().generation, 2);
}

#[test]
fn a_batch_is_taken_whole_or_not_at_all() {
    let kernel = Kernel::server();
    let before = kernel.current();
    // Its last rule is in no chain.
    let bad = rule(9, "missing", |out| verdict(out, ACCEPT, None));
    let flush = message(2, 0, 1, 0, |_| ());
    assert_eq!(kernel.faults(&batch(&[flush.clone(), table(2), bad])), [(9, ENOENT, 0x1c)]);
    // One without its end is not carried out, and nobody is told.
    let whole = batch(&[flush]);
    assert_eq!(kernel.faults(&whole[..whole.len() - 20]), []);
    assert!(std::sync::Arc::ptr_eq(&before, &kernel.current()));
}

#[test]
fn a_batch_for_another_generation_or_from_anyone_else_is_refused() {
    let kernel = Kernel::server();
    let begin = |generation: u32| {
        let mut out = crate::wire::Writer::new();
        let open = out.message(16, 1, 3, 0);
        out.put(&[0, 0, 0, 10]);
        out.u32(1, generation);
        out.close(open);
        let mut all = out.finish().unwrap();
        all.extend(&batch(&[table(4)])[20..]);
        all
    };
    assert_eq!(kernel.faults(&begin(7)), [(3, ERESTART, 0)]);
    assert_eq!(kernel.faults(&begin(1)), []);
    let nobody = Asker { may: false, ..asker() };
    for data in [begin(2), request(7, None, None)] {
        let reply = answer(&data, &nobody, &kernel).unwrap();
        let [told] = &said(&reply.answers[0])[..] else { panic!() };
        assert_eq!((told.kind, &told.body[..4], reply.dump.is_none()), (2, &(-EPERM).to_ne_bytes()[..], true));
    }
    assert_eq!(kernel.current().generation, 2);
}

#[test]
fn those_who_listen_are_told_of_what_changed() {
    let kernel = Kernel { heard: true, ..Kernel::new() };
    let reply = kernel.send(SERVER);
    let told = reply.told.unwrap().unwrap();
    let kinds: Vec<u16> = told.iter().flat_map(|data| said(data)).map(|said| said.kind & 0xff).collect();
    assert_eq!(kinds.iter().filter(|kind| **kind == 6).count(), 17);
    // The generation comes last, in a datagram of its own.
    assert_eq!((kinds.last(), said(told.last().unwrap()).len()), (Some(&15), 1));
    let refused = kernel.send(&batch(&[message(6, 0, 1, 1, |_| ())]));
    assert!(refused.told.is_none());
}

/// A rule's message names the one before it as the step leaves them, and none
/// for the first and the last of a chain, as on Linux.
#[test]
fn a_new_rule_is_told_with_its_place() {
    let kernel = Kernel { heard: true, ..Kernel::new() };
    let accept = |at| rule(at, "in", |out| verdict(out, ACCEPT, None));
    let first = |at| {
        let mut message = accept(at);
        message[6..8].copy_from_slice(&0x401u16.to_ne_bytes());
        message
    };
    let steps = [
        batch(&[table(1), chain(2, "in", None), accept(3), accept(4), accept(5), first(6), first(7)]),
        batch(&[accept(1)]),
        batch(&[accept(1), accept(2)]),
    ];
    // The chain is 6, 5, 2, 3, 4, and then 7, 8, 9.
    let places = [vec![(2, Some(5)), (3, Some(2)), (4, None), (5, Some(6)), (6, None)], vec![(7, None)], vec![(8, Some(7)), (9, None)]];
    for (step, places) in steps.iter().zip(places) {
        let told = kernel.send(step).told.unwrap().unwrap();
        let rules = told.iter().flat_map(|data| said(data)).filter(|said| said.kind & 0xff == 6);
        let number = |all: &[(u16, Vec<u8>)], kind| {
            let (_, value) = all.iter().find(|(other, _)| *other == kind)?;
            Some(u64::from_be_bytes(value[..].try_into().unwrap()))
        };
        let said: Vec<_> = rules.map(|said| attributes(&said.body[4..])).map(|all| (number(&all, 3).unwrap(), number(&all, 6))).collect();
        assert_eq!(said, places);
    }
}

/// What each damaged batch leaves, whether it was taken or not, can be listed,
/// and packets can run it.
#[test]
fn damaged_messages_are_refused_or_do_no_harm() {
    let requests: Vec<Vec<u8>> = [1, 4, 7, 10].iter().map(|&kind| request(kind, None, None)).collect();
    let packets = [
        ip("10.1.2.3", "10.0.0.1", TCP, &tcp(1000, 443, 2, 1, 0, 0)),
        ip("172.16.0.9", "10.0.0.1", UDP, &udp(1000, 60000, 4)),
        ip("fe80::1", "fe80::2", 58, &[135, 0, 0, 0, 0, 0, 0, 0]),
    ];
    let mut random = Random::new(26);
    let mut taken = 0;
    for round in 0..60_000 {
        let kernel = Kernel { heard: round % 4 == 0, ..Kernel::new() };
        let mut data = SERVER.to_vec();
        match round % 10 {
            0 => data.truncate(random.below(data.len())),
            // A small piece from elsewhere in it.
            1 => {
                let (from, to, len) = (random.below(data.len() - 64), random.below(data.len() - 64), random.below(64));
                data.copy_within(from..from + len, to);
            }
            2 => data = random.bytes(200),
            _ => crate::damage::damage(&mut data, &[20..5652], &mut random),
        }
        let reply = kernel.send(&data);
        assert!(reply.answers.iter().map(Vec::len).sum::<usize>() < 64 * data.len() + 1024);
        if kernel.current().generation == 0 {
            continue;
        }
        taken += 1;
        for request in &requests {
            kernel.list(request, 4096);
        }
        for bytes in &packets {
            kernel.run(crate::ruleset::Hook::Input, &packet(bytes, ETH0));
        }
    }
    assert!((1000..50_000).contains(&taken), "{taken}");
}

#[test]
fn without_memory_a_batch_fails_and_changes_nothing() {
    let kernel = Kernel { heard: true, ..Kernel::new() };
    let mut n = 0;
    loop {
        let before = kernel.current();
        let (reply, failed) = crate::fail_alloc::fail_nth(n, || answer(SERVER, &asker(), &kernel));
        if !failed {
            assert_eq!(kernel.current().generation, before.generation + 1);
            break;
        }
        // The fault comes to the one who asked, or its place is not known.
        if kernel.current().generation == before.generation {
            assert!(reply.map_or(true, |reply| !reply.answers.is_empty()), "allocation {n}");
        }
        n += 1;
    }
    assert!(n > 100, "{n}");
}
