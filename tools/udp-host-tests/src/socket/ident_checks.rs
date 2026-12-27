//! The registry's identifiers, which a member of a ping group can take all of.
use super::icmp::{enter, free_ident, Registry};
use crate::errno::EAGAIN;

/// The one free identifier is found wherever it is, and that there is none is
/// found in one walk of the table, not one for each identifier.
#[test]
fn a_full_registry_is_walked_once() {
    let sk = crate::endpoint();
    let registry = Registry::new();
    registry.with(|entries| (1024..=u16::MAX).for_each(|ident| enter(entries, Some(ident), &sk).unwrap()));
    let masked = crate::masked::longest(|| {
        assert_eq!(registry.with(|entries| free_ident(entries)), Err(EAGAIN));
    });
    assert!(masked < std::time::Duration::from_millis(50), "masked for {masked:?}");
    for ident in [1024, 40_000, u16::MAX] {
        registry.with(|entries| {
            entries.remove(usize::from(ident - 1024));
            assert_eq!(free_ident(entries), Ok(ident));
            enter(entries, Some(ident), &sk).unwrap();
        });
    }
}
