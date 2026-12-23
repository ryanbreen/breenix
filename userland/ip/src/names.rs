//! Names for the numbers of tables, protocols, scopes, and groups: the ones
//! ip-route(8), ip-address(8), and ip-link(8) predefine, and the ones an
//! administrator adds in the iproute2 configuration directories.
use crate::args::{digits, number, wrong};
use bu_netcfg::{fields, lines, optional, Net, Result};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Set {
    Table,
    Protocol,
    Scope,
    Group,
    AddressProtocol,
    Realm,
    Field,
}
const SETS: [(&str, &[(u32, &str)]); 7] = [
    (
        "rt_tables",
        &[
            (0, "unspec"),
            (253, "default"),
            (254, "main"),
            (255, "local"),
        ],
    ),
    (
        "rt_protos",
        &[
            (0, "unspec"),
            (1, "redirect"),
            (2, "kernel"),
            (3, "boot"),
            (4, "static"),
        ],
    ),
    (
        "rt_scopes",
        &[
            (0, "global"),
            (200, "site"),
            (253, "link"),
            (254, "host"),
            (255, "nowhere"),
        ],
    ),
    ("group", &[(0, "default")]),
    (
        "rt_addrprotos",
        &[
            (0, "unspec"),
            (1, "kernel_lo"),
            (2, "kernel_ra"),
            (3, "kernel_ll"),
        ],
    ),
    ("rt_realms", &[]),
    ("rt_dsfield", &[]),
];

type List = Vec<(u32, Vec<u8>)>;

#[derive(Default)]
pub struct Names {
    pub numeric: bool,
    pub sets: [Option<List>; 7],
}
impl Names {
    /// One set, read when it is first needed. A later file's names win.
    fn load(&mut self, net: &Net, set: Set) -> Result<&[(u32, Vec<u8>)]> {
        let slot = &mut self.sets[set as usize];
        if slot.is_none() {
            let (file, known) = SETS[set as usize];
            let mut list: Vec<_> = known
                .iter()
                .map(|&(n, s)| (n, s.as_bytes().to_vec()))
                .collect();
            // The administrator's file replaces the distribution's.
            let mut files = vec![];
            for dir in ["etc/iproute2", "usr/share/iproute2"] {
                let path = net.root.join(dir).join(file);
                if path.is_file() {
                    files.push(path);
                    break;
                }
            }
            for dir in ["usr/share/iproute2", "etc/iproute2"] {
                let more = net.root.join(dir).join(format!("{file}.d"));
                let mut extra: Vec<_> = std::fs::read_dir(more)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|x| x == "conf"))
                    .collect();
                extra.sort();
                files.extend(extra)
            }
            for path in files {
                for line in lines(&optional(path)?) {
                    let mut f = fields(line);
                    if let (Some(n), Some(name)) = (f.next().and_then(number), f.next()) {
                        list.push((n, name.into()))
                    }
                }
            }
            *slot = Some(list)
        }
        Ok(slot.as_deref().unwrap_or_default())
    }
    /// A number's name, or none when it has none or names are off.
    pub fn name(&mut self, net: &Net, set: Set, n: u32) -> Result<Option<Vec<u8>>> {
        if self.numeric {
            return Ok(None);
        }
        let list = self.load(net, set)?;
        Ok(list.iter().rfind(|(i, _)| *i == n).map(|(_, s)| s.clone()))
    }
    /// A number's name, or the number in decimal.
    pub fn text(&mut self, net: &Net, set: Set, n: u32) -> Result<Vec<u8>> {
        Ok(self
            .name(net, set, n)?
            .unwrap_or_else(|| n.to_string().into()))
    }
    /// The number that a word names or spells, refused with `why`.
    pub fn number(&mut self, net: &Net, set: Set, word: &[u8], why: &str) -> Result<u32> {
        let list = self.load(net, set)?;
        list.iter()
            .rfind(|(_, s)| s == word)
            .map(|(n, _)| *n)
            .or_else(|| match set {
                // A tos is hexadecimal with or without 0x before it.
                Set::Field => {
                    let bare = word.strip_prefix(b"0x").or(word.strip_prefix(b"0X"));
                    digits(bare.unwrap_or(word), 16)
                }
                _ => number(word),
            })
            .ok_or_else(|| wrong(word, why))
    }
}

/// The names of a hardware type, by its number (the rust-lang libc crate's
/// ARPHRD constants).
pub fn hardware(kind: u16) -> Option<&'static str> {
    Some(match kind {
        0 => "netrom",
        1 => "ether",
        32 => "infiniband",
        512 => "ppp",
        768 => "ipip",
        769 => "tunnel6",
        772 => "loopback",
        776 => "sit",
        778 => "gre",
        801 => "ieee802.11",
        802 => "ieee802.11/prism",
        803 => "ieee802.11/radiotap",
        823 => "gre6",
        0xfffe => "none",
        _ => return None,
    })
}
