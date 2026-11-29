//! Plan 14.4 / DEV-79(3): the reservable ordered map. The map must agree with
//! alloc's BTreeMap, a refused allocation must leave it unchanged, and inserts
//! inside a reservation must make no heap request at all.
use super::super::ordered::{OrderedMap, OrderedSet};
use super::dirty_heap_bound::sweep_allocation;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

struct Lcg(u64);
impl Lcg {
    fn next(&mut self, bound: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % bound
    }
}

fn same(map: &OrderedMap<u64, u64>, model: &BTreeMap<u64, u64>) {
    assert_eq!(map.len(), model.len());
    assert!(map.iter().map(|(k, v)| (*k, *v)).eq(model.iter().map(|(k, v)| (*k, *v))));
}

#[test]
fn ordered_map_matches_btreemap() {
    let mut rng = Lcg(0x15b);
    let mut map = OrderedMap::new();
    let mut model = BTreeMap::new();
    for step in 0..40_000u64 {
        let key = rng.next(3_000);
        match rng.next(8) {
            0..=3 => {
                let previous = map.try_insert(key, step).map_err(|_| ()).unwrap();
                assert_eq!(previous, model.insert(key, step));
            }
            4 | 5 => assert_eq!(map.remove(&key), model.remove(&key)),
            6 => assert_eq!(map.pop_first(), model.pop_first()),
            _ => {
                let end = key + rng.next(400);
                assert!(map.range(key..end).map(|(k, v)| (*k, *v))
                    .eq(model.range(key..end).map(|(k, v)| (*k, *v))));
                assert!(map.range(key..=end).rev().map(|(k, _)| *k)
                    .eq(model.range(key..=end).rev().map(|(k, _)| *k)));
                assert_eq!(map.get(&key), model.get(&key));
            }
        }
        if step % 997 == 0 { same(&map, &model); }
    }
    same(&map, &model);
    assert_eq!(map.first_key_value(), model.first_key_value());
    assert_eq!(map.last_key_value(), model.last_key_value());
    let copy = map.try_clone().unwrap();
    same(&copy, &model);
}

// Inserts inside a reservation make no heap request, whatever the existing
// chunk occupancy, for small and large reservations.
#[test]
fn ordered_map_reserved_inserts_never_allocate() {
    for pattern in 0..3u64 {
        for &n in &[1usize, 2, 7, 31, 32, 33, 64, 65, 200, 1_000] {
            let mut map = OrderedMap::new();
            let mut rng = Lcg(pattern * 1_000 + n as u64);
            let key = |rng: &mut Lcg, i: u64| match pattern {
                0 => 2 * i,
                1 => 1_000_000 - 2 * i,
                _ => rng.next(1 << 40) | 1,
            };
            for i in 0..(n as u64 * 3 + 50) {
                let k = key(&mut rng, i);
                map.try_insert(k, i).map_err(|_| ()).unwrap();
            }
            let before = map.len();
            // The counter sees a split: a full chunk with no reservation.
            let mut full = OrderedMap::new();
            for i in 0..64u64 { full.insert_reserved(i * 2, 0); }
            let ((), plain) = sweep_allocation(0, || { full.insert_reserved(1, 0); });
            assert!(plain > 0);
            map.reserve_inserts(n).unwrap();
            let fresh: Vec<u64> = (0..n as u64).map(|i| match pattern {
                0 => 2 * i + 1,
                1 => 1_000_001 - 2 * i,
                _ => rng.next(1 << 40) & !1,
            }).collect();
            let ((), requests) = sweep_allocation(0, || {
                for (i, &k) in fresh.iter().enumerate() {
                    map.insert_reserved(k, i as u64);
                }
            });
            assert_eq!(requests, 0, "pattern {pattern}, n {n}");
            assert!(map.len() > before);
        }
    }
}

// Each allocation a new-key insert can make, refused in turn, leaves the
// map exactly as it was.
#[test]
fn ordered_map_refused_insert_changes_nothing() {
    let mut map = OrderedMap::new();
    let mut model = BTreeMap::new();
    for i in 0..64u64 {
        map.try_insert(i * 10, i).map_err(|_| ()).unwrap();
        model.insert(i * 10, i);
    }
    // The chunk is full, so the next insert must split.
    let (_, requests) = sweep_allocation(0, || map.try_clone().unwrap());
    assert!(requests > 0);
    for refuse in 1..=4 {
        let mut copy = map.try_clone().unwrap();
        let (result, _) = sweep_allocation(refuse, || copy.try_insert(5, 99).map(|_| ()));
        if result.is_err() {
            same(&copy, &model);
        } else {
            assert_eq!(copy.get(&5), Some(&99));
        }
    }
    let mut set = OrderedSet::new();
    let (result, _) = sweep_allocation(1, || set.try_insert(3u64));
    assert!(result.is_err() && set.is_empty());
}

// Review M8 on #3362: appended keys land in the last chunk, so its splits
// stack up; it splits again after HALF more inserts, not HALF + 1. A
// reservation for n such inserts must cover those n inserts.
#[test]
fn ordered_map_reservation_covers_appended_splits() {
    for existing in [0u64, 1, 63, 64, 65, 200] {
        for n in (1..=3_000usize).step_by(31).chain([2_177]) {
            let mut map = OrderedMap::new();
            for i in 0..existing { map.try_insert(i, i).map_err(|_| ()).unwrap(); }
            map.reserve_inserts(n).unwrap();
            let ((), requests) = sweep_allocation(0, || {
                for i in 0..n as u64 { map.insert_reserved(existing + i, i); }
            });
            assert_eq!(requests, 0, "{existing} existing entries, {n} appended");
        }
    }
}
