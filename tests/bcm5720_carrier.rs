#[path = "../kernel/src/drivers/bcm5720/carrier.rs"]
mod carrier;
#[path = "../kernel/src/drivers/bcm5720/hold.rs"]
mod hold;
use carrier::{look, tell, Carrier, Reading, Sample, CONFIRMATIONS};
use std::cell::{Cell, RefCell};

/// A page, which counts how often it was given back.
struct Page<'a>(&'a Cell<u32>);

impl Drop for Page<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

/// A card that runs writes to its pages, so nobody else may get them before it has said
/// that it stopped.
#[test]
fn a_running_port_gives_its_memory_back_only_once_it_has_stopped() {
    let given = Cell::new(0);
    drop(hold::Held::new([Page(&given), Page(&given)]));
    assert_eq!(given.get(), 0, "dropped with the card running");
    hold::Held::new([Page(&given), Page(&given)]).end(false);
    assert_eq!(given.get(), 0, "the card did not say that it stopped");
    hold::Held::new([Page(&given), Page(&given)]).end(true);
    assert_eq!(given.get(), 2);
}

/// The worker is made with the port where it waits: without a worker the port is still
/// there, and is stopped.
#[test]
fn a_port_whose_worker_cannot_be_made_is_stopped() {
    let given = Cell::new(0);
    for (made, confirmed, back) in [(true, true, 0), (false, false, 0), (false, true, 1)] {
        let waiting = RefCell::new(Some(hold::Held::new(Page(&given))));
        let stopped = Cell::new(false);
        let started = hold::employ(
            || if made { Ok(()) } else { Err("no memory for a thread") },
            || waiting.borrow_mut().take(),
            |port| {
                stopped.set(true);
                port.end(confirmed);
            },
        );
        assert_eq!((started.is_ok(), stopped.get(), given.get()), (made, !made, back));
        assert_eq!(waiting.borrow().is_some(), made, "a worker finds its port");
    }
}

#[test]
fn a_port_that_never_attaches_is_left_alone_after_a_few_tries() {
    let waits: Vec<_> = (1..).map_while(hold::next_try).collect();
    assert_eq!(waits, [10_000, 20_000, 40_000, 80_000]);
}

/// A reading without a link that the next ones do not confirm is no loss: a link
/// that is lost negotiates for more than a second.
#[test]
fn a_reading_without_a_link_counts_when_the_next_ones_confirm_it() {
    let sample = |readings: &[bool]| {
        let mut left = readings.iter();
        let sample = look(|| left.next().map(|&up| Reading { up, dropped: !up }).ok_or("one too many"));
        (sample, left.len())
    };
    assert_eq!(sample(&[true, false]), (Ok(Sample::Up { dropped: false }), 1), "one reading is enough");
    assert_eq!(sample(&[false, true]), (Ok(Sample::Up { dropped: true }), 0));
    let mut readings = [false; CONFIRMATIONS as usize + 1];
    assert_eq!(sample(&readings), (Ok(Sample::Down), 0));
    readings[CONFIRMATIONS as usize] = true;
    assert_eq!(sample(&readings), (Ok(Sample::Up { dropped: true }), 0));
    // A failed reading says nothing of the link.
    assert_eq!(sample(&[false, false]), (Err("one too many"), 0));
    assert_eq!((0..70).filter(|&count| tell(count)).collect::<Vec<_>>(), [1, 2, 4, 8, 16, 32, 64]);
}

const UP: Result<Sample, &str> = Ok(Sample::Up { dropped: false });
const DOWN: Result<Sample, &str> = Ok(Sample::Down);

#[test]
fn errors_are_unknown_and_break_the_down_sequence() {
    let mut link = Carrier::linked();
    for _ in 0..20 {
        link.sample(Err("MDIO timeout"));
        assert!(link.up);
    }
    assert_eq!(link.failures, 20);
    for _ in 1..3 {
        link.sample(DOWN);
        assert!(link.up);
    }
    assert_eq!(link.failures, 0);
    link.sample(Err("PHY read failed"));
    for _ in 1..3 {
        link.sample(DOWN);
        assert!(link.up);
    }
    link.sample(DOWN);
    assert!(!link.up);
    link.sample(Err("PHY read failed"));
    assert!(!link.up);
    link.sample(UP);
    assert!(link.up);
    assert_eq!(link.failures, 0);
}

/// A link that comes back at another speed can still negotiate when it is first
/// looked at, and a reading that fails can take note of the drop away.
#[test]
fn the_speed_is_read_until_it_is_certain() {
    let mut link = Carrier::linked();
    assert!(link.unsettled(), "read at the start");
    link.settle();
    for sign in [Ok(Sample::Up { dropped: true }), DOWN, Err("PHY read failed")] {
        link.sample(UP);
        assert!(!link.unsettled(), "nothing happened");
        link.sample(sign);
        for _ in 0..5 {
            link.sample(UP);
            assert!(link.unsettled(), "{sign:?}: not read yet, however long that takes");
        }
        link.settle();
    }
    link.unsettle();
    assert!(link.unsettled());
    for _ in 0..3 {
        link.sample(DOWN);
    }
    assert!(!link.up && !link.unsettled(), "a link that is away has no speed");
}

#[test]
fn an_up_sample_cancels_transient_down_and_recovers_immediately() {
    let mut link = Carrier::linked();
    for _ in 0..10 {
        link.sample(DOWN);
        link.sample(DOWN);
        link.sample(UP);
        assert!(link.up);
    }
    for _ in 0..3 {
        link.sample(DOWN);
    }
    assert!(!link.up);
    link.sample(UP);
    assert!(link.up);
}
