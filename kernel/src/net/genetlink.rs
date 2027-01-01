//! Generic netlink: which families there are, and the requests of the two here,
//! `ethtool` and `TASKSTATS`, and SIOCETHTOOL's older calls beside the first
//! (`ethtool.rs` and `taskstats.rs` have their messages). The drivers say what they
//! know through `ports.rs`.
//!
//! Anyone may ask `ethtool`. A change, and a thread's figures, take the right to
//! administer the network.

use alloc::vec::Vec;

use super::ethtool::{self, Ask, Call, Counts, Features, Port, Record};
use super::interface::{Link, Name};
use super::netlink::{requests_by, Answer, LinkRow, Options, Refusal, Request};
use super::mii::{Change, Fault, Phy};
use super::{control, netdevice, ports, rtnetlink, taskstats};
use crate::fs::procfs::sysctl::RELEASE;
use crate::process::privilege::{require, Operation};
use crate::socket::netlink::{Listeners, NETLINK_GENERIC};
use crate::sync::SleepLock;
use crate::syscall::errno::{EBUSY, EINVAL, EIO, ENOBUFS, ENODEV, ENOENT, EOPNOTSUPP, EPERM};

/// Held by who changes something.
static CHANGES: SleepLock<()> = SleepLock::new(());

/// Carry out the requests in `data`, as `rtnetlink::answer` does.
pub fn answer(data: &[u8], port: u32, options: Options, limit: usize) -> Result<Vec<Vec<u8>>, i32> {
    let mut answer = Answer::new(port, limit);
    for request in requests_by(data, Ask::reads) {
        let result = match request.kind {
            taskstats::FAMILY => figures(&request, &mut answer),
            _ => Ask::read(&request).and_then(|ask| carry_out(&ask, &mut answer)),
        };
        answer.end(&request, result, options);
        if answer.failed() {
            break;
        }
    }
    answer.finish()
}

/// The figures of a thread or of a process.
fn figures(request: &Request, answer: &mut Answer) -> Result<(), Refusal> {
    require(Operation::NetAdmin).map_err(|_| EPERM)?;
    let whom = taskstats::read(request)?;
    crate::process::taskstats::with_record(whom, |record| taskstats::tell(answer, request, whom, record))?;
    Ok(())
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
            if changed {
                tell_monitor(link, ask.command);
            }
            Ok(())
        }
        ethtool::GET_STRINGS if !named && !ask.request.dumps() => ethtool::strings(ask, None, answer),
        _ if ask.request.dumps() && !named => {
            // What one does not know, it leaves out.
            each(&mut |link, row| {
                let _ = tell(ask, &known(link, row), answer);
            });
            Ok(())
        }
        _ => tell(ask, &port(asked(ask)?)?, answer),
    }
}

/// Tell the group of what `command` changed of `link`, or that a notice is lost.
fn tell_monitor(link: Link, command: u8) {
    let Ok(listeners) = Listeners::of(NETLINK_GENERIC) else { return };
    let notice = port(link).and_then(|port| ethtool::notice(command, &port));
    listeners.tell(ethtool::MONITOR, &notice.map_err(|_| ENOBUFS));
}

/// The port's thread put the settings of its link back.
pub(super) fn put_back(link: Link) {
    tell_monitor(link, ethtool::SET_LINK_MODES);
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

/// What is known of `link`.
fn port(link: Link) -> Result<Port, i32> {
    let mut found = Err(ENODEV);
    each(&mut |other, row| {
        if other == link {
            found = Ok(known(link, row));
        }
    });
    found
}

fn known(link: Link, row: &LinkRow) -> Port {
    let mut features = ports::features(link);
    if row.loopback {
        features = Features { wanted: ethtool::LOOPS, active: ethtool::LOOPS, ..features };
    }
    Port {
        index: row.index,
        name: row.name,
        linked: row.carrier,
        settings: ports::settings(link),
        features,
        rings: ports::rings(link),
        counts: row.statistics.filter(|_| ports::driver(link).is_some()).map(counts),
    }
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
    ports::want(link, asked.0, &before);
    let port = port(link)?;
    if ask.wants_reply() {
        ethtool::features_set(ask, &port, asked, &before, answer);
    }
    Ok(port.features != before)
}

/// Whether the PHY had something to do.
fn set_link_modes(ask: &Ask, link: Link) -> Result<bool, Refusal> {
    change_link(link, |phy| ethtool::order(ask, phy))
}

/// Have the PHY of `link` do what `order` says, which knows what it does now. True when
/// that is something.
fn change_link(link: Link, order: impl FnOnce(&Phy) -> Result<Option<Change>, Refusal>) -> Result<bool, Refusal> {
    let failed = |fault| match fault {
        Fault::Busy => Refusal { errno: EBUSY, why: "The port's last good settings are on their way back" },
        Fault::Phy(_) => Refusal { errno: EIO, why: "The PHY did not take it" },
    };
    ports::change_phy(link, order, failed)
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
        let restart = |phy: &Phy| if phy.negotiates { Ok(Some(Change::Restart)) } else { Err(EINVAL.into()) };
        change_link(link, restart).map_err(|refusal| refusal.errno)?;
    }
    ethtool::record(call, &port(link)?, ports::driver(link).as_ref(), ports::own_mac(link), RELEASE)
}
