//! Whose machine it is, by the names in fw_cfg's directory. DHCP, the log's port,
//! the write fence, and the check of the clock follow from it.
#[path = "../kernel/src/drivers/fw_cfg_names.rs"]
mod fw_cfg_names;
use fw_cfg_names::launched_by_us;

#[test]
fn only_a_launcher_of_breenix_makes_it_its_machine() {
    let ours = |names: &[&str]| launched_by_us(names.iter().copied());
    assert!(ours(&["etc/e820", "opt/breenix/mode", "opt/breenix/suite"]));
    assert!(ours(&["opt/breenix/launcher"]));
    // Any other machine with the device, such as a cloud's, or QEMU started by hand.
    assert!(!ours(&[]));
    assert!(!ours(&["etc/e820", "etc/acpi/tables", "bootorder", "opt/org.tianocore/StdoutToSerial"]));
    assert!(!ours(&["opt/breenix", "etc/opt/breenix/mode"]));
    // One that stands in for another, wherever the item is in the list.
    assert!(!ours(&["opt/breenix/stand-in", "opt/breenix/mode"]));
    assert!(!ours(&["opt/breenix/mode", "opt/breenix/stand-in"]));
}
