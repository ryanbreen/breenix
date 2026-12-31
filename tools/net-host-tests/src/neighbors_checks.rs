//! The table of a link's neighbors (`neighbors.rs`) in a network with more of them than have
//! a place of their own.
use super::neighbors::{Neighbors, Sent, State, Step, Waits, ASK_MS, KNOWN, REACHABLE_MS, ROOM_FOR_OTHERS};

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
    assert!(matches!(table.send(&addr, Packet, true, now), Sent::Held(None, _)), "{addr}");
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
    table.lookup(&addr, now).is_some_and(|(found, _)| found == mac(addr))
}

#[test]
fn a_sweep_pushes_out_no_neighbor_in_use() {
    let mut table = Table::new();
    table.learn(&GATEWAY, mac(GATEWAY), 0, is_gateway);
    table.entry(&3, mac(3), true, 0, is_gateway).unwrap().state = State::Permanent;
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
        assert!(matches!(table.send(&addr, Packet, false, now), Sent::Held(None, _)));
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
        assert!(matches!(table.send(&addr, Packet, true, 0), Sent::Held(None, _)));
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
