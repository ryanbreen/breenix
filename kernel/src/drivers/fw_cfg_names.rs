//! What the names in fw_cfg's file directory say of the machine. No kernel
//! dependency, so `tests/fw_cfg_names.rs` runs these rules on the host.

/// The names that Breenix's launchers give their items.
const OURS: &str = "opt/breenix/";

/// The item of a launcher whose machine stands in for another one.
const STAND_IN: &str = "opt/breenix/stand-in";

/// Whether a launcher of Breenix's started the machine, by its items. The device
/// alone says nothing: Google Compute Engine's machines answer its ports, too,
/// signature and all, and have none of these. Such a machine is one of its own,
/// with a network to ask for an address, and so is one that stands in for another.
pub fn launched_by_us(names: impl Iterator<Item = impl AsRef<str>>) -> bool {
    let mut ours = false;
    for name in names {
        let name = name.as_ref();
        if name == STAND_IN {
            return false;
        }
        ours |= name.starts_with(OURS);
    }
    ours
}
