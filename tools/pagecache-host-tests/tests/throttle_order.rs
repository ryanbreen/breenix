//! E3-9 (docs/plans/e3-page-cache.md 11.5): throttled writers retry in
//! arrival order, so a light writer is not starved behind a heavy one.
use pagecache_host_tests::dirty_limit::{ArrivalQueue, DirtyCount, MountCharge, QUEUE_SLOTS};

/// A writer as BreenFS admission drives one: it charges while no writer is
/// queued, else queues, and charges only as the head.
struct Writer {
    part: u64,
    parts: u32,
    ticket: Option<u64>,
    waits: u32,
}

impl Writer {
    fn new(part: u64, parts: u32) -> Writer {
        Writer { part, parts, ticket: None, waits: 0 }
    }

    /// One admission attempt: true when a part was charged.
    fn attempt(&mut self, count: &DirtyCount, queue: &ArrivalQueue, mount: &MountCharge, limit: u64) -> bool {
        if self.parts == 0 {
            return false;
        }
        let may = match self.ticket {
            None => queue.idle(),
            Some(ticket) => queue.turn(ticket),
        };
        if may && count.try_charge(mount, self.part, limit).is_ok() {
            if let Some(ticket) = self.ticket.take() {
                queue.depart(ticket);
            }
            self.parts -= 1;
            return true;
        }
        if self.ticket.is_none() {
            self.ticket = queue.enter();
        }
        self.waits += 1;
        false
    }
}

/// Two writers on one mount under a 100-page limit: a heavy writer of
/// 50-page parts that retries first after each release, and a light
/// writer of three 1-page parts. Each round the drain cleans one heavy part.
/// The light writer's waits are bounded by its own pages: it waits one round
/// per page, behind at most the heavy part that was queued before it. With
/// unordered retries the heavy writer would take each release and the
/// light writer would wait for the whole heavy stream (here it does not run within the check's 10 rounds).
#[test]
fn a_light_writer_waits_only_for_its_own_pages() {
    let (count, queue, mount) = (DirtyCount::new(), ArrivalQueue::new(), MountCharge::new());
    let mut heavy = Writer::new(50, 40);
    let mut light = Writer::new(1, 3);
    assert!(heavy.attempt(&count, &queue, &mount, 100));
    assert!(heavy.attempt(&count, &queue, &mount, 100));
    assert!(!light.attempt(&count, &queue, &mount, 100), "the light writer fit at the limit");
    let mut rounds = 0;
    while light.parts != 0 {
        rounds += 1;
        assert!(rounds <= 10, "the light writer waited {rounds} rounds");
        count.release(&mount, 50);
        heavy.attempt(&count, &queue, &mount, 100);
        light.attempt(&count, &queue, &mount, 100);
    }
    assert!(light.waits <= 3, "the light writer waited {} times for 3 pages", light.waits);
    assert!(rounds <= 3, "the light writer needed {rounds} drains for 3 pages");
    assert!(heavy.parts < 40, "the heavy writer made no progress");
}

/// A killed writer leaves the queue wherever it is: behind the head it is
/// skipped when it would be served, and as the head the next writer becomes
/// the head. The queue keeps arrival order for `QUEUE_SLOTS` writers; one more
/// waits for room.
#[test]
fn a_writer_that_leaves_does_not_hold_the_queue() {
    let queue = ArrivalQueue::new();
    assert!(queue.idle());
    let tickets: Vec<u64> = (0..4).map(|_| queue.enter().unwrap()).collect();
    assert!(!queue.idle());
    assert!(queue.turn(tickets[0]));
    // Ticket 1 is killed behind the head; ticket 2 still waits for ticket 0.
    queue.leave(tickets[1]);
    assert!(!queue.turn(tickets[2]));
    queue.depart(tickets[0]);
    assert!(queue.turn(tickets[2]), "the skipped ticket held the queue");
    // The head is killed: the next ticket becomes the head.
    queue.leave(tickets[2]);
    assert!(queue.turn(tickets[3]));
    queue.depart(tickets[3]);
    assert!(queue.idle());

    let held: Vec<u64> = (0..QUEUE_SLOTS).map(|_| queue.enter().unwrap()).collect();
    assert_eq!(queue.enter(), None, "a writer past the queue's slots took a ticket");
    queue.depart(held[0]);
    assert!(queue.enter().is_some(), "a departure made no room");
}
