//! The DHCPv6 client through the kernel's own files (RFC 8415): these checks play
//! the server, and the router whose flags have it asked.
use super::inet6_checks::*;
use super::router6_checks::{advert, hear, search, NEAR, ROUTER};
use super::tests::serial;
use crate::net::dhcp::Request;
use crate::net::ipv6::{self, Addr};
use crate::net::ndisc::Status;
use crate::net::own6::{Origin, FOREVER};
use crate::net::interface::Link;
use crate::net::{inet6, udp, NOW_MS};
use std::sync::atomic::Ordering;

const MANAGED: u8 = 0x80;
const OTHER: u8 = 0x40;
const SERVER: &[u8] = &[0, 3, 0, 1, 2, 0, 0, 0, 0, 0x11];
const SECOND: &[u8] = &[0, 3, 0, 1, 2, 0, 0, 0, 0, 0x22];
const LEASED: Addr = [0x20, 1, 0x0d, 0xb8, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0];
const NEXT: Addr = [0x20, 1, 0x0d, 0xb8, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1];
const NAMES: Addr = [0x20, 1, 0x0d, 0xb8, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x53];
const ALL_SERVERS: Addr = [0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 2];

fn now() -> u64 {
    NOW_MS.load(Ordering::Relaxed)
}

fn option(code: u16, value: &[u8]) -> Vec<u8> {
    [&code.to_be_bytes()[..], &(value.len() as u16).to_be_bytes(), value].concat()
}

/// A message this host sent: its kind, its transaction, and its options.
struct Asked {
    kind: u8,
    transaction: [u8; 3],
    options: Vec<(u16, Vec<u8>)>,
}

impl Asked {
    fn get(&self, code: u16) -> Option<&[u8]> {
        self.options.iter().find(|(known, _)| *known == code).map(|(_, value)| &value[..])
    }

    /// The addresses it names.
    fn addresses(&self) -> Vec<Addr> {
        let area = &self.get(3).unwrap()[12..];
        area.chunks(28).map(|option| { assert_eq!(option[..4], [0, 5, 0, 24]); option[4..20].try_into().unwrap() }).collect()
    }

    /// An answer of `kind` with the options every one has, and `more`.
    fn answer(&self, kind: u8, server: &[u8], more: &[Vec<u8>]) -> Vec<u8> {
        let own = option(1, self.get(1).unwrap());
        [&[kind][..], &self.transaction, &own, &option(2, server), &more.concat()].concat()
    }

    /// The addresses `(addr, preferred, valid)` for this message's association.
    fn association(&self, renew: u32, rebind: u32, addresses: &[(Addr, u32, u32)]) -> Vec<u8> {
        let mut value = self.get(3).unwrap()[..4].to_vec();
        value.extend([renew, rebind].iter().flat_map(|time| time.to_be_bytes()));
        for (addr, preferred, valid) in addresses {
            value.extend(option(5, &[&addr[..], &preferred.to_be_bytes(), &valid.to_be_bytes()].concat()));
        }
        option(3, &value)
    }
}

/// The messages to the servers since the last look.
fn asked() -> Vec<Asked> {
    let sent = frames().into_iter().filter(|(_, packet)| packet[6] == ipv6::UDP);
    sent.map(|(mac, packet)| {
        assert_eq!((mac, &packet[8..24], &packet[24..40]), (ipv6::group_mac(&ALL_SERVERS), &OWN[..], &ALL_SERVERS[..]));
        assert_eq!(packet[40..44], [2, 34, 2, 35]);
        assert_eq!(ipv6::checksum(&OWN, &ALL_SERVERS, ipv6::UDP, &packet[40..]), 0);
        let message = &packet[48..];
        let mut asked = Asked { kind: message[0], transaction: message[1..4].try_into().unwrap(), options: Vec::new() };
        let mut rest = &message[4..];
        while !rest.is_empty() {
            let len = usize::from(u16::from_be_bytes([rest[2], rest[3]]));
            asked.options.push((u16::from_be_bytes([rest[0], rest[1]]), rest[4..4 + len].to_vec()));
            rest = &rest[4 + len..];
        }
        asked
    })
    .collect()
}

/// Wait up to `seconds` for the next message, which is of `kind`.
fn wait(kind: u8, seconds: u64) -> Asked {
    for _ in 0..seconds * 10 {
        if let Some(asked) = asked().pop() {
            assert_eq!(asked.kind, kind);
            return asked;
        }
        after(100);
    }
    panic!("no message of kind {kind}");
}

fn say(message: &[u8]) {
    let datagram = udp::try_build_udp6_packet(&ROUTER, &OWN, 547, 546, message).unwrap();
    arrive(ROUTER, OWN, ipv6::UDP, 64, &datagram);
}

fn leased() -> Vec<(Addr, u64, u64)> {
    let own = inet6::own(Link::Ethernet(0)).into_iter().flatten().filter(|own| own.origin == Origin::Leased);
    own.map(|own| (own.addr, own.preferred_until, own.valid_until)).collect()
}

fn state() -> String {
    let text = inet6::proc_dhcp6().unwrap();
    text.lines().find_map(|line| line.strip_prefix("state: ")).unwrap().to_owned()
}

fn start(flags: u8) {
    inet6::dhcp_request(Link::FIRST, Request::Renew);
    fresh();
    hear(ROUTER, advert(0, flags, 1800, &[]));
}

/// A lease of `LEASED` for `preferred` and `valid` seconds, by all four
/// messages.
fn lease(preferred: u32, valid: u32) {
    start(MANAGED);
    let solicit = wait(1, 2);
    say(&solicit.answer(2, SERVER, &[solicit.association(0, 0, &[(LEASED, preferred, valid)])]));
    let request = wait(3, 2);
    say(&request.answer(7, SERVER, &[
        request.association(0, 0, &[(LEASED, preferred, valid)]),
        option(23, &NAMES),
        option(24, b"\x05lease\x04test\0"),
    ]));
}

/// Sections 18.2.1, 18.2.2, 18.2.4, and 18.2.5: the offers of the first second
/// are compared, and a lease is renewed, then rebound with anybody, and gone
/// when nobody answers.
#[test]
fn a_lease_is_taken_renewed_and_lost() {
    let _serial = serial();
    inet6::set_key([7; 16]);
    start(MANAGED);
    assert_eq!(state(), "SELECTING");
    let solicit = wait(1, 2);
    assert_eq!(solicit.get(1), Some(&[0, 3, 0, 1, 0x52, 0x54, 0, 0x12, 0x34, 0x56][..]));
    assert!(solicit.get(14).is_some() && solicit.addresses().is_empty());
    let offer = |server: &[u8], addr: Addr, more: Vec<u8>| {
        solicit.answer(2, server, &[solicit.association(0, 0, &[(addr, 100, 200)]), more])
    };
    say(&offer(SERVER, LEASED, Vec::new()));
    say(&offer(SECOND, NEXT, option(7, &[9])));
    // No address, and another host's question.
    say(&solicit.answer(2, SERVER, &[option(7, &[200]), option(3, &[solicit.get(3).unwrap(), &option(13, &[0, 2])[..]].concat())]));
    let mut others = offer(SERVER, LEASED, option(7, &[255]));
    others[3] ^= 1;
    say(&others);
    assert!(asked().is_empty(), "the second is not over");
    let request = wait(3, 2);
    assert_eq!((request.get(2), request.addresses()), (Some(SECOND), vec![NEXT]));
    let given = |asked: &Asked, valid: u32| asked.association(50, 80, &[(NEXT, 100, valid)]);
    say(&request.answer(7, SECOND, &[given(&request, 200), option(23, &NAMES), option(24, b"\x05lease\x04test\0")]));
    let began = now();
    assert_eq!(leased(), [(NEXT, began + 100_000, began + 200_000)]);
    assert!(!inet6::is_own(&NEXT), "it is checked first");
    (0..3).for_each(|_| after(1000));
    assert!(inet6::is_own(&NEXT));
    assert!(!inet6::reaches(None, &LEASED, NEAR), "who else is on the link is the router's to say");
    assert_eq!(servers()[0], Some(NAMES));
    let mut domains = Vec::new();
    inet6::domains(|domain| domains.push(domain.as_str().to_owned()));
    assert_eq!(domains, ["lease.test"]);
    let shown = inet6::proc_dhcp6().unwrap();
    assert_eq!(shown, "interface: eth0\nstate: BOUND\naddress: 2001:db8:1::101\npreferred_in: 97\nexpires_in: 197\nrenew_in: 47\nrebind_in: 77\n");

    let renew = wait(5, 50);
    assert!((50_000..51_000).contains(&(now() - began)) && renew.get(2) == Some(SECOND));
    assert_eq!((renew.addresses(), state()), (vec![NEXT], "RENEWING".to_owned()));
    say(&renew.answer(7, SECOND, &[given(&renew, 200)]));
    let began = now();
    assert_eq!(leased(), [(NEXT, began + 100_000, began + 200_000)]);
    assert!(inet6::is_own(&NEXT), "and is not checked again");
    // Its server is silent, and then everybody is.
    wait(5, 51);
    let again = wait(5, 12);
    assert_eq!(again.get(8), Some(&((now() - began - 50_000) as u16 / 10).to_be_bytes()[..]));
    while now() < began + 79_000 {
        after(1000);
    }
    // Its server may be asked once more until the time comes to ask anybody.
    let rebind = (0..20).find_map(|_| {
        after(100);
        asked().into_iter().find(|asked| asked.kind == 6)
    });
    let rebind = rebind.unwrap();
    assert_eq!((rebind.get(2), rebind.addresses(), state()), (None, vec![NEXT], "REBINDING".to_owned()));
    while now() < began + 200_000 {
        after(1000);
    }
    asked();
    assert!(leased().is_empty() && !inet6::link_of(&NEXT).is_some() && servers()[0].is_none());
    assert_eq!(state(), "SELECTING");
    wait(1, 30);
}

/// A server that lost the lease makes it again, one that takes it away has it
/// gone, and rapid commit saves two messages (sections 18.2.10.1 and 18.2.1).
#[test]
fn a_server_says_what_becomes_of_a_lease() {
    let _serial = serial();
    start(MANAGED);
    let solicit = wait(1, 2);
    let forever = solicit.association(0, 0, &[(LEASED, u32::MAX, u32::MAX)]);
    say(&solicit.answer(7, SERVER, &[forever.clone()]));
    assert!(leased().is_empty(), "nobody committed to that");
    say(&solicit.answer(7, SERVER, &[forever, option(14, &[])]));
    assert_eq!(leased(), [(LEASED, FOREVER, FOREVER)]);
    inet6::dhcp_request(Link::FIRST, Request::Renew);
    let renew = wait(5, 1);
    let unknown = option(3, &[renew.get(3).unwrap()[..12].to_vec(), option(13, &[0, 3])].concat());
    say(&renew.answer(7, SECOND, &[unknown]));
    let request = wait(3, 1);
    assert_eq!((request.get(2), request.addresses()), (Some(SECOND), vec![LEASED]));
    // Without a word on the address it stays, and another comes to it.
    say(&request.answer(7, SECOND, &[request.association(0, 0, &[(NEXT, 10, 20)])]));
    assert_eq!(leased().iter().map(|own| own.0).collect::<Vec<_>>(), [LEASED, NEXT]);
    let renew = wait(5, 6);
    say(&renew.answer(7, SECOND, &[renew.association(0, 0, &[(NEXT, 0, 0), (LEASED, 10, 20)])]));
    assert_eq!(leased(), [(LEASED, now() + 10_000, now() + 20_000)]);
}

/// Section 21.4 of RFC 9915: the server's times hold, and the client chooses one
/// that is 0.
#[test]
fn a_time_that_the_server_sets_is_kept() {
    let _serial = serial();
    for (renew, rebind, chosen) in [(60, 0, (60, 2880)), (0, 90, (54, 90)), (3000, 0, (3000, 4800)), (0, 0, (1800, 2880))] {
        start(MANAGED);
        let solicit = wait(1, 2);
        let given = solicit.association(renew, rebind, &[(LEASED, 3600, 7200)]);
        say(&solicit.answer(7, SERVER, &[option(14, &[]), given]));
        let shown = inet6::proc_dhcp6().unwrap();
        assert!(shown.ends_with(&format!("renew_in: {}\nrebind_in: {}\n", chosen.0, chosen.1)), "{renew} {rebind}: {shown}");
    }
}

/// An address that takes the place of another comes in a full lease, whichever
/// the server names first (section 18.2.10.1).
#[test]
fn a_full_lease_replaces_an_address() {
    let _serial = serial();
    start(MANAGED);
    let solicit = wait(1, 2);
    let numbered = |n: u8, valid: u32| { let mut addr = LEASED; addr[15] = n; (addr, valid, valid) };
    let four: Vec<_> = (0..4).map(|n| numbered(n, 200)).collect();
    say(&solicit.answer(7, SERVER, &[option(14, &[]), solicit.association(0, 0, &four)]));
    inet6::dhcp_request(Link::FIRST, Request::Renew);
    let renew = wait(5, 1);
    let next = [&[numbered(9, 200)][..], &four[..3], &[numbered(3, 0)]].concat();
    say(&renew.answer(7, SERVER, &[renew.association(0, 0, &next)]));
    let mut has: Vec<u8> = leased().iter().map(|own| own.0[15]).collect();
    has.sort();
    assert_eq!(has, [0, 1, 2, 9]);
}

/// A server that failed has told nothing: what is known stays, and it is asked
/// again (section 18.2.10).
#[test]
fn a_failure_is_no_answer() {
    let _serial = serial();
    start(OTHER);
    say(&wait(11, 2).answer(7, SERVER, &[option(23, &NAMES), option(32, &600u32.to_be_bytes())]));
    after(600_000);
    let again = asked().pop().unwrap();
    say(&again.answer(7, SERVER, &[option(13, &[0, 1])]));
    assert_eq!((servers()[0], state()), (Some(NAMES), "INFORMING".to_owned()));
    say(&wait(11, 2).answer(7, SERVER, &[option(23, &ROUTER)]));
    assert_eq!((servers()[0], state()), (Some(ROUTER), "INFORMED".to_owned()));
}

/// resolv.conf(5)'s line has whole domains, as many as its readers take.
#[test]
fn a_search_line_is_as_long_as_its_readers_take() {
    let _serial = serial();
    start(OTHER);
    let inform = wait(11, 2);
    let line = || { let mut text = String::new(); inet6::search(&mut text); text };
    assert_eq!(line(), "");
    // 210 characters each.
    let long = |n: u8| [&[1, n][..], &[&[63][..], &[b'x'; 63]].concat().repeat(3), &[16], &[b'y'; 16], &[0]].concat();
    say(&inform.answer(7, SERVER, &[option(24, &[long(b'a'), long(b'b')].concat())]));
    hear(ROUTER, advert(0, OTHER, 1800, &[&search(600, &[long(b'c'), long(b'd'), long(b'e')].concat())]));
    let text = line();
    let words: Vec<_> = text.strip_suffix('\n').unwrap().split(' ').collect();
    assert_eq!((words[0], words.len(), text.len()), ("search", 5, 6 + 4 * 211 + 1));
    assert!(words[1..].iter().zip(["a.", "b.", "c.", "d."]).all(|(word, first)| word.starts_with(first) && word.len() == 210));
}

/// RFC 4861 section 4.2's O flag: name servers alone, until they are asked for
/// again, and M later has addresses asked for.
#[test]
fn name_servers_come_alone() {
    let _serial = serial();
    start(OTHER);
    let inform = wait(11, 2);
    assert!(inform.get(3).is_none() && inform.get(2).is_none());
    say(&inform.answer(7, SERVER, &[option(23, &[NAMES, ROUTER].concat()), option(32, &1200u32.to_be_bytes())]));
    assert_eq!(servers()[..3], [Some(NAMES), Some(ROUTER), None]);
    assert!(leased().is_empty() && state() == "INFORMED");
    after(1_199_000);
    assert!(asked().is_empty());
    after(1000);
    assert_eq!(asked()[0].kind, 11);
    // A server's come first, and what both name is there once.
    hear(ROUTER, advert(0, OTHER, 1800, &[&super::router6_checks::dns(600, &[ROUTER, OWN]), &search(600, b"\x03lan\0")]));
    assert_eq!(servers()[..4], [Some(NAMES), Some(ROUTER), Some(OWN), None]);
    hear(ROUTER, advert(0, MANAGED | OTHER, 1800, &[]));
    wait(1, 2);
}

/// Sections 18.2.7 and 18.2.8: a lease is given back, by request and with the
/// address taken away by hand, and an address that another node has declined.
#[test]
fn a_lease_is_given_back() {
    let _serial = serial();
    lease(3600, 7200);
    (0..3).for_each(|_| after(1000));
    assert!(asked().is_empty() && inet6::is_own(&LEASED));
    assert!(inet6::dhcp_request(Link::FIRST, Request::Release));
    assert!(!inet6::link_of(&LEASED).is_some(), "it is not used from then on");
    let release = asked().pop().unwrap();
    assert_eq!((release.kind, release.get(2), release.addresses()), (8, Some(SERVER), vec![LEASED]));
    assert_eq!((0..60).map(|_| { after(1000); asked().len() }).sum::<usize>(), 3, "four in all");
    hear(ROUTER, advert(0, MANAGED, 1800, &[]));
    after(10_000);
    assert!(asked().is_empty() && state() == "released");
    inet6::dhcp_request(Link::FIRST, Request::Renew);
    assert_eq!(asked()[0].kind, 1);

    lease(3600, 7200);
    after(1000);
    inet6::remove_address(Link::Ethernet(0), &LEASED, 128).unwrap();
    assert_eq!(asked().pop().unwrap().kind, 8);
    // That holds on the next link too, until the interface is taken down.
    for asks in [false, true] {
        fresh();
        hear(ROUTER, advert(0, MANAGED, 1800, &[]));
        after(10_000);
        assert_eq!(asked().iter().any(|message| message.kind == 1), asks);
        inet6::forget_set(Link::Ethernet(0));
    }

    lease(3600, 7200);
    arrive_icmp(PEER, ipv6::ALL_NODES, 255, neighbor(136, 0x20, LEASED, &link_option(2, PEER_MAC)));
    let decline = asked().pop().unwrap();
    assert_eq!((decline.kind, decline.addresses()), (9, vec![LEASED]));
    assert!(!inet6::link_of(&LEASED).is_some());
    say(&decline.answer(7, SERVER, &[]));
    after(9_000);
    assert!(asked().is_empty());
    wait(1, 2);
    // One set by hand on top of a leased one is nobody's to take away.
    lease(3600, 7200);
    (0..3).for_each(|_| after(1000));
    assert!(inet6::own(Link::Ethernet(0))[0].is_some_and(|own| own.status == Status::Valid));
    fresh();
    assert!(leased().is_empty(), "the lease went with the link");
}

/// Cut, long, and random messages: nothing comes of them but what a whole one
/// says.
#[test]
fn a_hostile_server_changes_nothing() {
    let _serial = serial();
    start(MANAGED);
    let solicit = wait(1, 2);
    let good = solicit.answer(7, SERVER, &[option(14, &[]), solicit.association(1, 2, &[(LEASED, 100, 200)])]);
    for cut in 0..good.len() {
        say(&good[..cut]);
        assert!(leased().is_empty(), "cut at {cut}");
    }
    let refused = |more: &[Vec<u8>], why: &str| {
        say(&solicit.answer(7, SERVER, &[&[option(14, &[])], more].concat()));
        assert!(leased().is_empty(), "{why}");
    };
    refused(&[solicit.association(9, 2, &[(LEASED, 100, 200)])], "the times are the wrong way round");
    refused(&[solicit.association(0, 0, &[(LEASED, 201, 200), (OWN, 1, 2), (ipv6::ALL_NODES, 1, 2)])], "no such addresses");
    let start_again = || { while !asked().is_empty() {} ; start(MANAGED); wait(1, 2) };
    let solicit = start_again();
    let mut other = solicit.association(0, 0, &[(LEASED, 100, 200)]);
    other[4] ^= 1;
    say(&solicit.answer(7, SERVER, &[option(14, &[]), other]));
    assert!(leased().is_empty(), "another interface's");
    say(&solicit.answer(7, &[1; 131], &[option(14, &[]), solicit.association(0, 0, &[(LEASED, 100, 200)])]));
    assert!(leased().is_empty(), "no server's identifier is that long");
    let solicit = start_again();
    let many: Vec<_> = (0..40).map(|n| { let mut addr = LEASED; addr[15] = n; (addr, 100, 200) }).collect();
    say(&solicit.answer(7, SERVER, &[option(14, &[]), solicit.association(0, 0, &many)]));
    assert_eq!(leased().len(), 4);
    for n in 0..20_000 {
        let mut noise = vec![0; (crate::random::next_u64() % 200) as usize];
        crate::random::fill(&mut noise);
        if let [_, code, _, len, ..] = &mut noise[..] {
            (*code, *len) = ([3, 13, 23, 24, 7, 82][n % 6], *len % 60);
        }
        noise.iter_mut().step_by(4).take(1).for_each(|byte| *byte = 0);
        let last = asked().pop().unwrap_or(Asked { kind: 0, ..Asked { kind: 0, transaction: solicit.transaction, options: solicit.options.clone() } });
        say(&last.answer([2, 7][n % 2], SERVER, &[option(14, &[]), noise]));
        if n % 50 == 0 {
            after(1000);
        }
    }
    assert!(leased().len() <= 4);
    fresh();
}

/// The addresses alone of the name servers.
fn servers() -> [Option<Addr>; 12] {
    let all = inet6::servers();
    core::array::from_fn(|at| all[at].map(|(addr, _)| addr))
}
