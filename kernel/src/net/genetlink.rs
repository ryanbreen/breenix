//! Generic netlink: which families there are, and the requests of the one here,
//! `ethtool`, and SIOCETHTOOL's older calls beside it (`ethtool.rs` has their
//! messages). The drivers say what they know through `ports.rs`.
//!
//! Anyone may ask. A change takes the right to administer the network.

use alloc::vec::Vec;

use super::ethtool::{self, Ask, Call, Counts, Features, Order, Port, Record};
use super::interface::{Link, Name};
use super::netlink::{requests_by, Answer, LinkRow, Options, Refusal};
use super::{control, mii, netdevice, ports, rtnetlink};
use crate::fs::procfs::sysctl::RELEASE;
use crate::process::privilege::{require, Operation};
use crate::socket::netlink::{Listeners, NETLINK_GENERIC};
use crate::sync::SleepLock;
use crate::syscall::errno::{EINVAL, EIO, ENODEV, ENOENT, EOPNOTSUPP, EPERM};

/// Held by who changes something.
static CHANGES: SleepLock<()> = SleepLock::new(());

/// Carry out the requests in `data`, as `rtnetlink::answer` does.
pub fn answer(data: &[u8], port: u32, options: Options, limit: usize) -> Result<Vec<Vec<u8>>, i32> {
    let mut answer = Answer::new(port, limit);
    for request in requests_by(data, Ask::reads) {
        let result = Ask::read(&request).and_then(|ask| carry_out(&ask, &mut answer));
        answer.end(&request, result, options);
        if answer.failed() {
            break;
        }
    }
    answer.finish()
}

fn carry_out(ask: &Ask, answer: &mut Answer) -> Result<(), Refusal> {
    match ask.request.kind {
        ethtool::CONTROLLER => return ethtool::families(ask, answer),
        ethtool::FAMILY => {}
        _ => return Err(ENOENT.into()),
    }
    let named = ask.index.is_some() || ask.name.is_some();
    match ask.command {
        ethtool::SET_LINK_MODES | ethtool::SET_FEATURES => {
            require(Operation::NetAdmin).map_err(|_| EPERM)?;
            let _one = CHANGES.lock();
            let link = asked(ask)?;
            let changed = if ask.command == ethtool::SET_FEATURES {
                set_features(ask, link, answer)?
            } else {
                set_link_modes(ask, link)?
            };
            if let (true, Ok(listeners)) = (changed, Listeners::of(NETLINK_GENERIC)) {
                let notice = port(link, ask.command).and_then(|port| ethtool::notice(ask.command, &port));
                listeners.tell(ethtool::MONITOR, &notice);
            }
            Ok(())
        }
        ethtool::GET_STRINGS if !named && !ask.request.dumps() => ethtool::strings(ask, None, answer),
        _ if ask.request.dumps() && !named => {
            // What one does not know, it leaves out.
            each(&mut |link, row| {
                let _ = known(link, row, ask.command).map_err(Refusal::from).and_then(|port| tell(ask, &port, answer));
            });
            Ok(())
        }
        _ => tell(ask, &port(asked(ask)?, ask.command)?, answer),
    }
}

fn tell(ask: &Ask, port: &Port, answer: &mut Answer) -> Result<(), Refusal> {
    match ask.command {
        ethtool::GET_STRINGS => ethtool::strings(ask, Some(port), answer),
        _ => ethtool::tell(ask, port, answer),
    }
}

/// The interface that `ask` is about.
fn asked(ask: &Ask) -> Result<Link, Refusal> {
    let none = Refusal { errno: ENODEV, why: "There is no such interface" };
    let by_name = ask.name.map(|name| named(&name)).transpose().map_err(|_| none)?;
    let by_index = match ask.index {
        Some(index) => Some(control::bound_link(index).ok().flatten().ok_or(none)?),
        None => None,
    };
    match (by_index, by_name) {
        (Some(one), Some(other)) if one != other => Err(none),
        (None, None) => Err(Refusal { errno: EINVAL, why: "The interface is missing" }),
        (one, other) => one.or(other).ok_or(none),
    }
}

fn named(name: &Name) -> Result<Link, i32> {
    netdevice::present(control::names().exactly(name)?, &control::devices())
}

fn each(f: &mut dyn FnMut(Link, &LinkRow)) {
    let names = control::names();
    rtnetlink::list_links(true, &mut |row| {
        if let Some(link) = names.link(row.index) {
            f(link, &row);
        }
    });
}

/// What is known of `link`, as far as `command` asks for it.
fn port(link: Link, command: u8) -> Result<Port, i32> {
    let mut found = Err(ENODEV);
    each(&mut |other, row| {
        if other == link {
            found = known(link, row, command);
        }
    });
    found
}

fn known(link: Link, row: &LinkRow, command: u8) -> Result<Port, i32> {
    let about_link = matches!(command, ethtool::GET_LINK_INFO | ethtool::GET_LINK_MODES | ethtool::SET_LINK_MODES);
    // A PHY takes a while to answer.
    let settings = if about_link { ports::settings(link).map_err(|_| EIO)? } else { None };
    let mut features = ports::features(link);
    if row.loopback {
        features = Features { wanted: ethtool::LOOPS, active: ethtool::LOOPS, ..features };
    }
    Ok(Port {
        index: row.index,
        name: row.name,
        linked: row.carrier,
        settings,
        features,
        rings: ports::rings(link),
        counts: row.statistics.filter(|_| ports::driver(link).is_some()).map(counts),
    })
}

/// The driver's counters from those of `struct rtnl_link_stats64`.
fn counts(all: [u64; 18]) -> Counts {
    let [received, sent, bytes_in, bytes_out, _, _, dropped_in, dropped_out, many, ..] = all;
    [received, bytes_in, many, dropped_in, sent, bytes_out, dropped_out]
}

/// Whether the features in use, or asked for, are others than before.
fn set_features(ask: &Ask, link: Link, answer: &mut Answer) -> Result<bool, Refusal> {
    let before = ports::features(link);
    let asked = ethtool::features(ask, &before)?;
    ports::want(link, asked.0 & before.can);
    let port = port(link, ask.command)?;
    if ask.wants_reply() {
        ethtool::features_set(ask, &port, asked, &before, answer);
    }
    Ok(port.features != before)
}

/// Whether the PHY has something to do.
fn set_link_modes(ask: &Ask, link: Link) -> Result<bool, Refusal> {
    let failed = |_| Refusal { errno: EIO, why: "The PHY does not answer" };
    ports::with_phy(link, |phy| {
        let now = mii::look(phy).map_err(failed)?;
        let order = ethtool::order(ask, &now)?;
        match order {
            Order::Nothing => {}
            Order::Advertise(modes) => mii::advertise(phy, modes).map_err(failed)?,
            Order::Force { fast, full } => mii::force(phy, fast, full).map_err(failed)?,
        }
        Ok(order != Order::Nothing)
    })
    .unwrap_or(Err(EOPNOTSUPP.into()))
}

/// Whether there is an interface with this name.
pub fn there_is(name: &Name) -> Result<(), i32> {
    named(name).map(|_| ())
}

/// One of SIOCETHTOOL's calls about the interface `name`.
pub fn call(name: &Name, call: Call) -> Result<Record, i32> {
    let link = named(name)?;
    if call == Call::Restart {
        require(Operation::NetAdmin).map_err(|_| EPERM)?;
        let _one = CHANGES.lock();
        ports::with_phy(link, |phy| {
            if !mii::look(phy).map_err(|_| EIO)?.negotiates {
                return Err(EINVAL);
            }
            mii::restart(phy).map_err(|_| EIO)
        })
        .unwrap_or(Err(EOPNOTSUPP))?;
    }
    ethtool::record(call, &port(link, 0)?, ports::driver(link).as_ref(), ports::own_mac(link), RELEASE)
}
