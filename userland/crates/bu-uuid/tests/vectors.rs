use bu_uuid::{Uuid, Variant};
use std::time::Duration;

#[test]
fn rfc_9562_appendix_a() {
    let instant = Duration::from_secs(1645557742);
    let seed = 0x919108f752d13320b3c89f6bdeced846u128.to_be_bytes();
    for (id, expected) in [
        (
            Uuid::v1(instant, seed),
            "c232ab00-9414-11ec-b3c8-9f6bdeced846",
        ),
        (
            Uuid::v6(instant, seed),
            "1ec9414c-232a-6b00-b3c8-9f6bdeced846",
        ),
        (
            Uuid::v7(instant, seed),
            "017f22e2-79b0-7320-b3c8-9f6bdeced846",
        ),
        (Uuid::v4(seed), "919108f7-52d1-4320-b3c8-9f6bdeced846"),
    ] {
        assert_eq!(id.to_string(), expected);
        assert_eq!(Uuid::parse(expected.as_bytes()), Some(id));
        assert_eq!(id.variant(), Variant::Rfc);
    }
    assert!(Uuid::parse(b"00000000-0000-0000-0000-00000000000g").is_none());
    assert_eq!(Uuid([0; 16]).variant(), Variant::Ncs);
    assert_eq!(Uuid([255; 16]).variant(), Variant::Future);
    assert_eq!(Uuid([192; 16]).variant(), Variant::Microsoft);
}
