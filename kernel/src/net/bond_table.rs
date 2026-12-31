//! The bond in the interface table: a port behind those of the cards, with a name, addresses,
//! and a lease as they have. The cards' ports that belong to it have none, and nothing goes
//! by them for themselves. `bonding.rs` decides which of them carries.

use super::{text, valid_name, Link, Name, Port, Table, CARDS, IFNAMSIZ};
use crate::syscall::errno::{EBUSY, EEXIST, EINVAL, ENODEV, EOPNOTSUPP};

impl Table {
    /// The bond, if there is one.
    pub fn bond(&self) -> Option<Link> {
        self.has_bond.then(|| Link::Ethernet(self.cards()))
    }

    /// Make the bond, which is down, with this name, or with `bond0` for an empty one. EEXIST
    /// for the name of another interface, and EOPNOTSUPP while there is a bond: there can be one.
    pub fn add_bond(&mut self, wanted: &Name) -> Result<Link, i32> {
        let wanted = if text(wanted).is_empty() { super::name("bond0") } else { *wanted };
        if !valid_name(&wanted) || matches!(text(&wanted), b"all" | b"default") {
            return Err(EINVAL);
        }
        if self.names.exactly(&wanted).is_ok() {
            return Err(EEXIST);
        }
        if self.has_bond {
            return Err(EOPNOTSUPP);
        }
        let slot = self.cards();
        self.ports[usize::from(slot)] = Port { up: false, linked: false, ..Port::NEW };
        self.has_bond = true;
        self.names.ports = slot + 1;
        self.names.set(Link::Ethernet(slot), wanted);
        self.refresh();
        Ok(Link::Ethernet(slot))
    }

    /// Take it down, ahead of `remove_bond`.
    pub fn down_bond(&mut self) {
        if let Some(port) = self.bond().and_then(|bond| self.port_mut(bond)) {
            port.up = false;
        }
        self.refresh();
    }

    /// Take it away, with its addresses and routes. Its ports are released before that.
    pub fn remove_bond(&mut self) {
        let Some(bond) = self.bond() else { return };
        self.strip(bond);
        self.names.set(bond, [0; IFNAMSIZ]);
        self.has_bond = false;
        self.names.ports -= 1;
        self.refresh();
    }

    /// Whether `link` may be made a port of the bond: a card's port that is down.
    pub fn may_join(&self, link: Link) -> Result<(), i32> {
        self.bond().ok_or(ENODEV)?;
        let port = self.port(link).filter(|_| self.is_card(link)).ok_or(EINVAL)?;
        if port.up || port.bonded { Err(EBUSY) } else { Ok(()) }
    }

    /// Whether it is a card's port, of the bond or not.
    fn is_card(&self, link: Link) -> bool {
        link.port().is_some_and(|port| port < usize::from(self.cards()).min(CARDS))
    }

    /// Make `link` a port of the bond. It has the bond's MTU, and is up from now on.
    pub fn join(&mut self, link: Link) {
        self.strip(link);
        let mtu = self.bond().map(|bond| self.mtu(bond));
        if let Some(port) = self.port_mut(link) {
            // Its next default route goes behind the others' again.
            (port.bonded, port.up, port.metric) = (true, true, None);
            port.mtu = mtu.unwrap_or(port.mtu);
        }
        self.refresh();
    }

    /// Release it, down.
    pub fn part(&mut self, link: Link) {
        if let Some(port) = self.port_mut(link) {
            (port.bonded, port.up) = (false, false);
        }
        self.refresh();
    }

    /// The bond's MTU is that of its ports.
    pub fn spread_mtu(&mut self) {
        let Some(mtu) = self.bond().map(|bond| self.mtu(bond)) else { return };
        self.ports.iter_mut().filter(|port| port.bonded).for_each(|port| port.mtu = mtu);
        self.refresh();
    }

    /// Whether `link` is a port of the bond.
    pub fn is_bonded(&self, link: Link) -> bool {
        self.port(link).is_some_and(|port| port.bonded)
    }

    /// Take all addresses and routes of `link` away, and its lease.
    fn strip(&mut self, link: Link) {
        self.addresses.retain(|address| address.link != link);
        self.routes.retain(|route| route.link != Some(link));
        if let Some(port) = self.port_mut(link) {
            port.lease = None;
        }
    }
}
