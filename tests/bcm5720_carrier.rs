#[path = "../kernel/src/drivers/bcm5720/carrier.rs"]
mod carrier;
use carrier::{look, tell, Carrier, Reading, Sample, CONFIRMATIONS};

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
