//! The table of a link's neighbors (`neighbors.rs`) in a network with more of them than have
//! a place of their own.
use super::neighbors::{
    list, Lack, Neighbors, Sent, State, Step, Waits, ASK_MS, KNOWN, MOST, REACHABLE_MS, ROOM, ROOM_FOR_OTHERS,
};

struct Packet;

impl Waits for Packet {
    fn bytes(&self) -> usize {
        1
    }
}

const FIRST: usize = 32;
const GATEWAY: u32 = 7;
/// The first address that this host does not send to.
const STRANGERS: u32 = 1 << 20;
type Table = Neighbors<u32, Packet, FIRST>;

fn mac(addr: u32) -> [u8; 6] {
    let [a, b, c, d] = addr.to_be_bytes();
    [2, 0, a, b, c, d]
}

fn is_gateway(addr: &u32) -> bool {
    *addr == GATEWAY
}

/// A socket sends to `addr`, which answers.
fn meet(table: &mut Table, addr: u32, now: u64) {
    assert!(matches!(table.send(&addr, Packet, true, now, is_gateway), Sent::Held(None, _)), "{addr}");
    assert!(table.first_question(&addr, now), "{addr}");
    table.learn(&addr, mac(addr), now, is_gateway);
    table.find(&addr).unwrap().confirm(now, now + REACHABLE_MS);
    assert!(table.take_pending(&addr).is_some());
}

/// Addresses in no order, each once.
fn addresses(count: usize) -> impl Iterator<Item = u32> {
    (0..count as u32).map(|n| n * 617 % 65_521)
}

fn known(table: &mut Table, addr: u32, now: u64) -> bool {
    table.lookup(&addr, true, now).is_some_and(|(found, _)| found == mac(addr))
}

#[test]
fn a_sweep_pushes_out_no_neighbor_in_use() {
    let mut table = Table::new();
    table.learn(&GATEWAY, mac(GATEWAY), 0, is_gateway);
    table.entry(&3, Some(mac(3)), true, 0, is_gateway).unwrap().state = State::Permanent;
    // 617 is a prime, so these are neither of the two.
    let used = || addresses(KNOWN - 1).skip(1);
    used().for_each(|addr| meet(&mut table, addr, 1_000));
    assert_eq!(table.iter().count(), KNOWN);
    for addr in STRANGERS..STRANGERS + 5_000 {
        table.learn(&addr, mac(addr), 2_000, is_gateway);
    }
    assert_eq!(table.iter().count(), KNOWN);
    assert!(used().chain([GATEWAY, 3]).all(|addr| known(&mut table, addr, 2_000)));

    // This host answers a stranger all the same, and its answer waits until that one is
    // found, with the room that is there for others.
    for addr in STRANGERS..STRANGERS + 2 * ROOM_FOR_OTHERS as u32 {
        let now = 3_000 + u64::from(addr - STRANGERS) * ASK_MS;
        assert!(matches!(table.send(&addr, Packet, false, now, is_gateway), Sent::Held(None, _)));
        assert!(table.first_question(&addr, now));
        while table.poll(now, ASK_MS).is_some() {}
        table.learn(&addr, mac(addr), now, |addr| is_gateway(addr) || *addr < STRANGERS);
        let given = core::iter::from_fn(|| table.poll(now, ASK_MS)).find(|(_, step)| matches!(step, Step::Give(..)));
        assert!(matches!(given, Some((to, Step::Give(at, _))) if to == addr && at == mac(addr)), "{addr}");
    }

    // A neighbor of a socket has a place in any case: that of the one used longest ago.
    let mut table = Table::new();
    used().chain([65_522, 65_523]).for_each(|addr| meet(&mut table, addr, 1_000));
    let oldest = used().next().unwrap();
    assert!(used().all(|addr| known(&mut table, addr, 1_000)));
    [65_522, 65_523].iter().for_each(|addr| assert!(known(&mut table, *addr, 1_000)));
    meet(&mut table, 65_524, 2_000);
    assert!(!known(&mut table, oldest, 2_000) && known(&mut table, 65_524, 2_000));
    assert_eq!(table.iter().count(), KNOWN);

    // Those that were not confirmed for a while give their places to strangers too.
    table.learn(&STRANGERS, mac(STRANGERS), 1_500 + REACHABLE_MS, is_gateway);
    assert!(known(&mut table, STRANGERS, 1_500 + REACHABLE_MS));
}

#[test]
fn each_neighbor_is_found_while_others_come_and_go() {
    let mut table = Table::new();
    let all: Vec<u32> = addresses(KNOWN).collect();
    all.iter().for_each(|addr| assert!(table.learn(addr, mac(*addr), 0, is_gateway)));
    let (gone, stay): (Vec<_>, Vec<_>) = all.iter().partition(|addr| *addr % 3 == 0);
    gone.iter().for_each(|addr| assert!(table.remove(addr)));
    assert!(gone.iter().all(|addr| table.get(addr).is_none()));
    assert!(stay.iter().all(|addr| table.get(addr).is_some_and(|neighbor| neighbor.mac == mac(*addr))));
    gone.iter().for_each(|addr| assert!(table.learn(addr, mac(*addr), 0, is_gateway)));
    assert!(all.iter().all(|addr| known(&mut table, *addr, 0)));

    // Each that was used is asked 5 s later, and goes when it does not answer.
    let mut asked = 0;
    for second in 0..9 {
        while let Some((_, step)) = table.poll(second * 1_000, ASK_MS) {
            assert_eq!(second, if matches!(step, Step::Gone(_)) { 8 } else { 5 + asked / KNOWN as u64 });
            asked += u64::from(matches!(step, Step::Ask(_)));
        }
    }
    assert_eq!((asked, table.iter().count(), table.next_due()), (3 * KNOWN as u64, 0, None));
}

#[test]
fn a_neighbor_is_learned_without_memory_for_its_place() {
    let mut table = Table::new();
    (0..FIRST as u32).for_each(|addr| meet(&mut table, addr, 0));
    for addr in 100..102 {
        assert!(matches!(table.send(&addr, Packet, true, 0, is_gateway), Sent::Held(None, _)));
    }
    for refused in 0..2 {
        let addr = 100 + refused as u32;
        let (_, reached) = crate::fail_alloc::fail_nth(refused, || table.learn(&addr, mac(addr), 0, is_gateway));
        assert!(reached && known(&mut table, addr, 0) && table.take_pending(&addr).is_some());
        // It has the place of the one used longest ago.
        assert!(!known(&mut table, refused as u32, 0));
    }
    assert!(known(&mut table, GATEWAY, 0));
}

/// A table full of neighbors that `is_kept` names, so that none gives its place to another.
fn full() -> Table {
    let mut table = Table::new();
    addresses(KNOWN).for_each(|addr| meet(&mut table, addr, 0));
    table
}

fn is_kept(addr: &u32) -> bool {
    *addr < STRANGERS
}

/// Defect: a neighbor that had answered while the table was full got the hardware address 0
/// once there was a place for it, when its next answer came with the address it had.
#[test]
fn a_neighbor_keeps_its_address_when_it_gets_a_place() {
    let mut table = full();
    assert!(matches!(table.send(&STRANGERS, Packet, false, 0, is_kept), Sent::Held(None, _)));
    assert!(table.entry(&STRANGERS, None, false, 0, is_kept).is_none(), "nobody knows its address");
    assert!(table.learn(&STRANGERS, mac(STRANGERS), 0, is_kept));
    table.find(&STRANGERS).unwrap().confirm(0, REACHABLE_MS);
    for free in [false, true] {
        if free {
            assert!(table.remove(&617));
        }
        let neighbor = table.entry(&STRANGERS, None, false, 1, is_kept).unwrap();
        assert_eq!((neighbor.mac, neighbor.state), (mac(STRANGERS), State::Reachable { until: REACHABLE_MS }));
    }
    // It has a place now, which another one can take.
    assert!(table.learn(&617, mac(617), 1, is_kept) && table.get(&STRANGERS).is_none());
    // Without any address there is no entry, and nobody goes for it.
    assert!(table.entry(&(STRANGERS + 1), None, true, 1, |_| false).is_none());
    assert_eq!(table.iter().count(), KNOWN);
}

/// Defect: one that was set to stay while the table was full was among those that are asked
/// for, and went with them.
#[test]
fn a_permanent_neighbor_has_a_place_or_is_refused() {
    let mut table = full();
    assert!(matches!(table.send(&STRANGERS, Packet, true, 0, is_kept), Sent::Held(None, _)));
    for _ in 0..2 {
        assert!(table.entry(&STRANGERS, Some(mac(1)), true, 0, is_kept).is_none());
        // It is asked for as before, and has its own address when it answers.
        table.learn(&STRANGERS, mac(STRANGERS), 0, is_kept);
        assert!(known(&mut table, STRANGERS, 0));
    }
    assert!(table.remove(&617));
    table.entry(&STRANGERS, Some(mac(1)), true, 0, is_kept).unwrap().state = State::Permanent;
    table.forget_learned();
    assert_eq!(table.iter().map(|neighbor| neighbor.addr).collect::<Vec<_>>(), [STRANGERS]);
}

/// Defect: with each place for the questions of others taken, a stranger's packet had the
/// gateway asked for no more.
#[test]
fn a_gateway_is_asked_for_until_it_answers() {
    for by_socket in [false, true] {
        let mut table = Table::new();
        let room = if by_socket { ROOM } else { ROOM_FOR_OTHERS } as u32;
        for addr in [GATEWAY].into_iter().chain(STRANGERS..STRANGERS + room - 1) {
            assert!(matches!(table.send(&addr, Packet, by_socket, 0, is_gateway), Sent::Held(None, _)));
            assert!(table.first_question(&addr, 0));
        }
        let mut ask = |addr, now| table.send(&addr, Packet, by_socket, now, is_gateway);
        assert!(matches!(ask(1, ASK_MS - 1), Sent::Refused(_, Lack::Room)));
        for addr in 1..room {
            assert!(matches!(ask(addr + STRANGERS * 2, ASK_MS), Sent::Held(None, [Some(_), None, None])));
        }
        assert!(matches!(ask(1, ASK_MS), Sent::Refused(_, Lack::Room)));
        assert!(table.get(&GATEWAY).is_some_and(|gateway| gateway.is_incomplete()));
    }
}

/// Defect: a neighbor that came between the count and the copy pushed the last one out of
/// the list, and who listened to changes heard that it was gone.
#[test]
fn a_list_is_whole_while_neighbors_come() {
    for (comes, looks) in [(0, 2), (1, 5), (KNOWN / 2, 4)] {
        let (mut table, mut seen) = (Table::new(), 0);
        addresses(KNOWN / 2).for_each(|addr| assert!(table.learn(&addr, mac(addr), 0, is_gateway)));
        let listed = list(|list| {
            let count = table.iter().count();
            if count <= list.capacity() {
                list.extend(table.iter().map(|neighbor| neighbor.addr));
            }
            // Others come before the next look, in the middle of the order.
            addresses(KNOWN).skip(table.iter().count()).take(comes).for_each(|addr| {
                table.learn(&addr, mac(addr), 0, is_gateway);
            });
            seen += 1;
            count
        });
        let mut listed = listed.unwrap();
        listed.sort();
        let mut all: Vec<u32> = addresses(listed.len()).collect();
        all.sort();
        assert_eq!(listed, all, "{comes} at a time");
        assert!(seen <= looks && listed.capacity() <= MOST, "{seen} looks");
    }
    let (refused, reached) = crate::fail_alloc::fail_nth(0, || list::<u32>(|_| 1));
    assert!(reached && refused.is_err());
}

/// Defect: a neighbor that was known before a socket sent to it did not count as a socket's.
#[test]
fn a_neighbor_that_a_socket_finds_known_stays() {
    let mut table = Table::new();
    addresses(KNOWN).for_each(|addr| assert!(table.learn(&addr, mac(addr), 0, is_gateway)));
    addresses(KNOWN).for_each(|addr| table.find(&addr).unwrap().confirm(0, REACHABLE_MS));
    // Forwarded packets went to the others, and later.
    let (used, others): (Vec<u32>, Vec<u32>) = addresses(KNOWN).partition(|addr| *addr % 2 == 0);
    used.iter().for_each(|addr| assert!(table.lookup(addr, true, 1).is_some()));
    others.iter().for_each(|addr| assert!(table.lookup(addr, false, 1).is_some()));
    for addr in STRANGERS..STRANGERS + 5_000 {
        table.learn(&addr, mac(addr), 2, is_gateway);
        assert!(table.lookup(&addr, false, 2).is_some());
    }
    assert!(used.iter().all(|addr| table.get(addr).is_some()));
    assert_eq!(others.iter().filter(|addr| table.get(addr).is_some()).count(), usize::from(others.contains(&GATEWAY)));
}
