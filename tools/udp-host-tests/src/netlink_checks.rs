//! netlink(7)'s messages, against the layouts that rtnetlink(7) and the libc
//! crate have.

use crate::net::ip::Ip;
use crate::net::ipv6::Addr;
use crate::net::netlink::{rule as rule_of, *};

use super::tests::serial;
use crate::errno::{EINVAL, EOPNOTSUPP};
use crate::net::interface::Rule;
use crate::net::notices::LISTENERS;
use crate::socket::addr::SockAddr;
use crate::socket::netlink;

/// A bind that fails leaves the socket in its groups, and one that listens is
/// counted once.
#[test]
fn a_refused_bind_changes_nothing() {
    let _serial = serial();
    let sk = netlink::open(3, 0).unwrap();
    let bind = |port, groups| sk.ops().bind(&sk, &SockAddr::Netlink { port, groups });
    let now = || (sk.ops().local_name(&sk), LISTENERS.load(std::sync::atomic::Ordering::Relaxed));
    let at = |port, groups| SockAddr::Netlink { port, groups };
    bind(5, 0x40).unwrap();
    assert_eq!(now(), (at(5, 0x40), 1));
    assert_eq!((bind(6, 0x101), bind(6, 0), now()), (Err(EINVAL), Err(EINVAL), (at(5, 0x40), 1)));
    bind(0, 0x101).unwrap();
    assert_eq!(now(), (at(5, 0x101), 1));
    bind(5, 0).unwrap();
    assert_eq!(now(), (at(5, 0), 0));
}

const REQUEST: u16 = 1;
const ACK: u16 = 4;
const DUMP: u16 = 0x300;
const HEADER: usize = 16;
const PORT: u32 = 0x8000_0001;

/// A message with a fixed part and attributes, as a program sends it.
pub fn message(kind: u16, flags: u16, fixed: &[u8], attributes: &[(u16, &[u8])]) -> Vec<u8> {
    let mut all = vec![0; 4];
    all.extend(kind.to_ne_bytes());
    all.extend(flags.to_ne_bytes());
    all.extend(7u32.to_ne_bytes());
    all.extend([0; 4]);
    all.extend(fixed);
    for (kind, data) in attributes {
        all.extend((data.len() as u16 + 4).to_ne_bytes());
        all.extend(kind.to_ne_bytes());
        all.extend(*data);
        all.resize(all.len().next_multiple_of(4), 0);
    }
    let len = all.len() as u32;
    all[..4].copy_from_slice(&len.to_ne_bytes());
    all
}

fn addr(text: &str) -> Addr {
    text.parse::<std::net::Ipv6Addr>().unwrap().octets()
}

pub fn only(data: &[u8]) -> Request<'_> {
    let mut requests = requests(data);
    let request = requests.next().unwrap();
    assert!(requests.next().is_none());
    request
}

fn answers(data: &[u8], options: Options, answer: impl Fn(&Request, &mut Answer) -> Result<(), Refusal>) -> Vec<Vec<u8>> {
    let mut all = Answer::new(PORT, usize::MAX);
    for request in requests(data) {
        let result = answer(&request, &mut all);
        all.end(&request, result, options);
    }
    all.finish().unwrap()
}

fn word(bytes: &[u8], at: usize) -> i32 {
    i32::from_ne_bytes(bytes[at..at + 4].try_into().unwrap())
}

/// Every reader, over whatever `data` is.
fn read(data: &[u8]) {
    for request in requests(data) {
        let _ = LinkRequest::read(&request);
        let _ = AddressRequest::read(&request);
        let _ = RouteRequest::read(&request);
        let _ = NeighborRequest::read(&request);
        let _ = (rule_of(&request), statistics(&request));
        let _ = (family(&request), address_index(&request), route_table(&request));
        let _ = (wants_cached(&request), wants_proxies(&request));
        let _ = answers(data, Options { cap_ack: false, ext_ack: true }, |_, _| Err(unsupported("no")));
    }
}

/// The same numbers in each run.
pub fn random() -> impl FnMut() -> u64 {
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    }
}

#[test]
fn cut_long_and_random_requests_are_read_without_harm() {
    let six = addr("2001:db8::5");
    let whole = [
        message(NEW_LINK, REQUEST, &[0; 16], &[(3, b"eth0\0"), (4, &1400u32.to_ne_bytes())]),
        message(NEW_ADDRESS, REQUEST, &[10, 64, 0, 0, 2, 0, 0, 0], &[(1, &six), (2, &six), (6, &[9; 16]), (8, &[0; 4])]),
        message(NEW_ROUTE, REQUEST, &[10, 64, 0, 0, 254, 3, 0, 1, 0, 0, 0, 0], &[(1, &six), (5, &six), (4, &[2, 0, 0, 0])]),
        message(NEW_NEIGHBOR, REQUEST, &[10, 0, 0, 0, 2, 0, 0, 0, 128, 0, 0, 0], &[(1, &six), (2, &[1; 6])]),
        message(NEW_ROUTE, REQUEST, &[10, 64, 0, 0, 254, 3, 0, 1, 0, 0, 0, 0], &[(1, &six), (8, &[8, 0, 2, 0, 0x14, 5, 0, 0])]),
        message(NEW_RULE, REQUEST, &[2, 24, 24, 0, 100, 0, 0, 1, 0, 0, 0, 0], &[(1, &six[..4]), (2, &six[..4]), (3, b"eth0\0"), (10, &[5; 4])]),
        message(GET_STATISTICS, REQUEST, &[0, 0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0], &[]),
    ];
    for message in &whole {
        for len in 0..=message.len() {
            read(&message[..len]);
            // The same, with a length that agrees with what is left.
            let mut cut = message[..len].to_vec();
            if len >= 4 {
                cut[..4].copy_from_slice(&(len as u32).to_ne_bytes());
            }
            read(&cut);
        }
    }
    let mut random = random();
    for _ in 0..200_000 {
        let mut message = whole[random() as usize % whole.len()].clone();
        for _ in 0..random() % 6 {
            let at = random() as usize % message.len();
            message[at] = random() as u8;
        }
        message.extend((0..random() % 40).map(|n| n as u8));
        read(&message);
    }
    // An attribute that says it is longer than the message, and one of the
    // wrong size.
    let mut long = whole[1].clone();
    long[HEADER + 8] = 0xff;
    assert_eq!(AddressRequest::read(&only(&long)).unwrap_err().errno, 22);
    let short = message(NEW_ADDRESS, REQUEST, &[10, 64, 0, 0, 2, 0, 0, 0], &[(2, &[1; 4])]);
    assert_eq!(AddressRequest::read(&only(&short)).unwrap_err().errno, 22);
}

/// An IPv4 address to set has the prefix of the message with IFA_LOCAL alone
/// too. One to take away has it only beside IFA_ADDRESS.
#[test]
fn an_ipv4_address_has_the_prefix_of_its_message() {
    let ip = [192, 0, 2, 7];
    let prefix = |kind: u16, attributes: &[(u16, &[u8])]| {
        let data = message(kind, REQUEST, &[2, 24, 0, 0, 2, 0, 0, 0], attributes);
        AddressRequest::read(&only(&data)).unwrap().prefix
    };
    assert_eq!(prefix(NEW_ADDRESS, &[(2, &ip)]), Some(24));
    assert_eq!(prefix(DELETE_ADDRESS, &[(2, &ip)]), None);
    assert_eq!(prefix(DELETE_ADDRESS, &[(1, &ip), (2, &ip)]), Some(24));
}

/// `ip route flush` sends each route it was told of back as one to delete.
#[test]
fn a_listed_route_is_read_back_as_the_one_to_delete() {
    let row = RouteRow {
        to: addr("2001:db8:5::").into(),
        len: 48,
        kind: RTN_UNICAST,
        table: TABLE_MAIN,
        protocol: 3,
        scope: SCOPE_GLOBAL,
        gateway: Some(addr("fe80::2").into()),
        index: Some(2),
        metric: Some(77),
        source: Some(addr("2001:db8::7").into()),
        mtu: 1400,
        expires: Some(30),
        preference: Some(-1),
        on_link: true,
        looked_up: false,
    };
    let dump = message(GET_ROUTE, REQUEST | DUMP, &[10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], &[]);
    let told = answers(&dump, Options::default(), |request, answer| {
        row.write(answer, request);
        Ok(())
    });
    let [datagram] = &told[..] else { panic!("{} datagrams", told.len()) };
    let len = word(datagram, 0) as usize;
    let mut back = datagram[..len].to_vec();
    back[4..6].copy_from_slice(&DELETE_ROUTE.to_ne_bytes());
    back[6..8].copy_from_slice(&(REQUEST | ACK).to_ne_bytes());
    let ask = RouteRequest::read(&only(&back)).unwrap();
    assert_eq!((ask.to, ask.len, ask.gateway), (row.to, row.len, row.gateway));
    assert_eq!((ask.index, ask.metric, ask.table), (row.index, row.metric, row.table));
    assert_eq!((ask.refuses, ask.protocol, ask.on_link), (Some(false), 3, true));
    assert_eq!((ask.source, ask.mtu), (row.source, Some(row.mtu)));
    // The list's end follows, with the sequence number and the port.
    let end = &datagram[len..];
    assert_eq!((end.len(), end[4], word(end, 8), word(end, 12) as u32), (20, 3, 7, PORT));
    // A route with this host's own address is not one to delete.
    let local = RouteRow { kind: RTN_LOCAL, ..row };
    let told = answers(&dump, Options::default(), |request, answer| {
        local.write(answer, request);
        Ok(())
    });
    let mut back = told[0][..word(&told[0], 0) as usize].to_vec();
    back[6..8].copy_from_slice(&REQUEST.to_ne_bytes());
    assert_eq!(RouteRequest::read(&only(&back)).unwrap_err().errno, 95);
}

/// What a route's metrics may say: an MTU that each link takes, and no more.
#[test]
fn a_route_has_an_mtu_and_no_other_metrics() {
    let read = |family: u8, metrics: &[u8]| {
        let scope = if family == 2 { SCOPE_LINK } else { SCOPE_GLOBAL };
        let data = message(NEW_ROUTE, REQUEST, &[family, 0, 0, 0, 254, 3, scope, 1, 0, 0, 0, 0], &[(4, &[2, 0, 0, 0]), (8, metrics)]);
        RouteRequest::read(&only(&data)).map(|ask| ask.mtu).map_err(|refusal| refusal.errno)
    };
    let metric = |kind: u16, value: u32| {
        let mut bytes = [8u16.to_ne_bytes(), kind.to_ne_bytes()].concat();
        bytes.extend(value.to_ne_bytes());
        bytes
    };
    assert_eq!(read(2, &metric(2, 1300)), Ok(Some(1300)));
    assert_eq!((read(2, &metric(2, 0)), read(2, &[])), (Ok(Some(0)), Ok(None)));
    assert_eq!((read(2, &metric(2, 68)), read(2, &metric(2, 67))), (Ok(Some(68)), Err(EOPNOTSUPP)));
    assert_eq!((read(10, &metric(2, 1280)), read(10, &metric(2, 1279))), (Ok(Some(1280)), Err(EOPNOTSUPP)));
    // `mtu lock`, and `advmss`.
    assert_eq!(read(2, &[metric(1, 4), metric(2, 1300)].concat()), Err(EOPNOTSUPP));
    assert_eq!(read(2, &metric(8, 1000)), Err(EOPNOTSUPP));
    assert_eq!(read(2, &[6, 0, 2, 0, 1, 2, 0, 0]), Err(EINVAL));
}

/// `ip rule flush` sends each rule it was told of back as one to delete.
#[test]
fn a_listed_rule_is_read_back_as_the_one_to_delete() {
    let name = |text: &str| Some(crate::net::interface::name(text));
    let all = Rule { priority: 900, protocol: 4, ..Rule::ALL };
    for rule in [
        all,
        Rule { priority: 0, table: Some(70_000), ..all },
        Rule { from: ([192, 0, 2, 0], 24), to: ([198, 51, 100, 7], 32), not: true, ..all },
        Rule { came: name("eth0"), leaves: name("lo"), mark: 0x10, mask: 0xf0, suppress: Some(0), ..all },
        Rule { table: None, ..all },
    ] {
        let dump = message(GET_RULE, REQUEST | DUMP, &[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], &[]);
        let told = answers(&dump, Options::default(), |request, answer| {
            RuleRow { v6: false, rule, comes: true, leaves: true }.write(answer, request);
            Ok(())
        });
        let mut back = told[0][..word(&told[0], 0) as usize].to_vec();
        assert_eq!(back[4..6], NEW_RULE.to_ne_bytes());
        back[4..6].copy_from_slice(&DELETE_RULE.to_ne_bytes());
        back[6..8].copy_from_slice(&REQUEST.to_ne_bytes());
        // A table of rules has it, and then no more.
        let mut table = crate::net::interface::Table::new();
        table.add_rule(&rule, Some(rule.priority), true).unwrap();
        let which = rule_of(&only(&back)).unwrap();
        table.delete_rule(&which).unwrap();
        assert!(!table.rule_list().as_slice().contains(&rule), "{rule:?}");
        assert_eq!(table.rule_list().as_slice().len(), 2);
    }
    // What no rule here looks at, or does, is refused.
    let refused = |fixed: [u8; 12], attributes: &[(u16, &[u8])]| {
        let data = message(NEW_RULE, REQUEST, &fixed, attributes);
        rule_of(&only(&data)).unwrap_err().errno
    };
    let fixed = |family, tos, table, action| [family, 0, 0, tos, table, 0, 0, action, 0, 0, 0, 0];
    assert_eq!(refused(fixed(10, 0, 100, 1), &[]), EOPNOTSUPP);
    assert_eq!(refused(fixed(2, 16, 100, 1), &[]), EOPNOTSUPP);
    assert_eq!(refused(fixed(2, 0, 100, 6), &[]), EOPNOTSUPP);
    assert_eq!(refused(fixed(2, 0, 100, 1), &[(20, &[0; 8])]), EOPNOTSUPP);
    assert_eq!(refused(fixed(2, 0, 0, 1), &[]), EINVAL);
    assert_eq!(refused([2, 33, 0, 0, 100, 0, 0, 1, 0, 0, 0, 0], &[(1, &[1; 4])]), EINVAL);
    assert_eq!(refused([2, 24, 0, 0, 100, 0, 0, 1, 0, 0, 0, 0], &[]), EINVAL);
}

/// rtnetlink(7)'s groups: what is gone, what is new, and what became different,
/// each once, with the time that is left. A router that renews says nothing new
/// of its route, but the addresses under its prefix last longer.
#[test]
fn listeners_hear_the_difference() {
    let route = |last: u16, protocol, expires| {
        let to = Ip::from(addr(&format!("2001:db8:{last}::")));
        Row::Route(RouteRow {
            to,
            len: 48,
            kind: 1,
            table: 254,
            protocol,
            scope: 0,
            gateway: None,
            index: Some(2),
            metric: Some(1024),
            source: None,
            mtu: 0,
            expires,
            preference: None,
            on_link: false,
            looked_up: false,
        })
    };
    let address = |ip: Ip, valid| {
        let label = None;
        Row::Address(AddressRow { index: 2, ip, peer: ip, prefix: 24, scope: 0, flags: 0, label, broadcast: None, preferred: FOREVER, valid })
    };
    let neighbor = |last, state| {
        let ip = Ip::from([192, 0, 2, last]);
        Row::Neighbor(NeighborRow { index: 2, ip, mac: Some([2; 6]), state, router: false, proxy: false })
    };
    let (four, six) = (Ip::from([192, 0, 2, 9]), Ip::from(addr("2001:db8::9")));
    let told = |before: &[Row], after: &[Row]| {
        let mut all = Vec::new();
        differences(before, after, 100, |group, notice| all.push((group, notice.unwrap())));
        all
    };
    let kinds = |all: &[(u32, Vec<u8>)]| -> Vec<(u32, u16)> {
        all.iter().map(|(group, notice)| (*group, u16::from_ne_bytes([notice[4], notice[5]]))).collect()
    };
    // 9 is of a router, and 3 is by hand.
    let before = [address(four, FOREVER), address(six, 130), route(1, 9, Some(150)), route(2, 3, Some(150)), neighbor(1, 2), neighbor(2, 2)];
    assert!(told(&before, &before).is_empty());
    let after = [address(six, 160), route(1, 9, Some(900)), route(2, 3, Some(900)), route(3, 3, None), neighbor(2, 4)];
    let all = told(&before, &after);
    assert_eq!(kinds(&all), [
        (5, DELETE_ADDRESS),
        (9, NEW_ADDRESS),
        (11, NEW_ROUTE),
        (11, NEW_ROUTE),
        (3, DELETE_NEIGHBOR),
        (3, NEW_NEIGHBOR),
    ]);
    // IFA_CACHEINFO is attribute 6: the preferred and the valid time.
    let cache = all[1].1.windows(4).position(|at| at == [20, 0, 6, 0]).unwrap() + 4;
    assert_eq!((word(&all[1].1, cache), word(&all[1].1, cache + 4)), (-1, 60));
    // The same way by hand beside a router's comes and goes by itself.
    let (one, both) = ([route(1, 9, None)], [route(1, 9, None), route(1, 2, None)]);
    assert_eq!(kinds(&told(&one, &both)), [(11, NEW_ROUTE)]);
    assert_eq!(kinds(&told(&both, &one)), [(11, DELETE_ROUTE)]);
    // Nobody asked: no sequence number and no port.
    assert!(all.iter().all(|(_, notice)| word(notice, 0) as usize == notice.len() && notice[8..16] == [0; 8]));
}

#[test]
fn answers_say_what_became_of_each_request() {
    let delete = message(DELETE_ROUTE, REQUEST | ACK, &[10, 0, 0, 0, 254, 0, 0, 0, 0, 0, 0, 0], &[(16, &[0; 4])]);
    let options = Options { cap_ack: true, ext_ack: true };
    let refuse = |request: &Request, _: &mut Answer| RouteRequest::read(request).map(|_| ());
    let told = answers(&delete, options, refuse);
    let error = &told[0];
    assert_eq!((error[4], word(error, 16)), (2, -95));
    // The request's header, then the words with the NUL that ends them.
    assert_eq!(error[20..36], delete[..HEADER]);
    let words = u16::from_ne_bytes([error[36], error[37]]) as usize;
    assert_eq!((error[38], error[36 + words - 1]), (1, 0));
    assert!(error[40..36 + words - 1].starts_with(b"A route has"));
    // Without that option there are none, and the request is quoted whole.
    let told = answers(&delete, Options::default(), refuse);
    assert_eq!((word(&told[0], 0) as usize, &told[0][20..]), (20 + delete.len(), &delete[..]));

    // A list of many is in datagrams that a page holds, each whole messages.
    let dump = message(GET_ADDRESS, REQUEST | DUMP, &[0; 8], &[]);
    let told = answers(&dump, options, |request, answer| {
        for last in 0..200u8 {
            let row = AddressRow {
                index: 2,
                ip: Ip::from([192, 0, 2, last]),
                peer: Ip::from([192, 0, 2, last]),
                prefix: 24,
                scope: SCOPE_GLOBAL,
                flags: 0,
                label: Some(*b"eth0\0\0\0\0\0\0\0\0\0\0\0\0"),
                broadcast: None,
                preferred: FOREVER,
                valid: 9,
            };
            row.write(answer, request);
        }
        Ok(())
    });
    let mut kinds = Vec::new();
    for datagram in &told {
        assert!(datagram.len() <= 4096);
        let mut rest = &datagram[..];
        while !rest.is_empty() {
            let len = word(rest, 0) as usize;
            kinds.push(rest[4]);
            rest = &rest[len..];
        }
    }
    assert_eq!((kinds.len(), kinds[0], kinds[200]), (201, 20, 3));
    // What does not fit in the socket's room is lost, and said to be.
    let mut small = Answer::new(PORT, 100);
    let request = only(&dump);
    for _ in 0..3 {
        small.end(&request, Err(5.into()), options);
    }
    assert!(small.failed());
    assert_eq!(small.finish().unwrap_err(), 105);
}
