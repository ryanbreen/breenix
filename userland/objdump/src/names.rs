//! Which symbol names an address.
use crate::View;
use bu_elf::{cli::*, versions::Versions, Elf, Relocation, Section};
use std::cmp::Reverse;

/// The kinds of a symbol, the one that names an address first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Class {
    Function,
    Object,
    Other,
}
pub struct Label {
    pub name: Vec<u8>,
    pub value: u64,
    pub size: u64,
    pub section: usize,
    pub class: Class,
    /// Global symbols come before weak ones, and those before local ones.
    rank: u8,
    /// An entry of the procedure linkage table, which the symbol table does not hold.
    synthetic: bool,
}
pub struct Labels {
    all: Vec<Label>,
    /// They come from the dynamic table: the file is stripped.
    dynamic: bool,
}

/// A name and the distance from it.
pub struct Place<'a> {
    pub name: &'a [u8],
    pub offset: u64,
    /// The address comes before the symbol.
    pub before: bool,
    pub label: Option<&'a Label>,
}

impl Labels {
    pub fn new(v: &View) -> Result<Self> {
        let e = v.e;
        let mut labels = Vec::new();
        let table = |kind| e.sections.iter().find(|s| s.kind == kind);
        let versions = e.versions().map_err(bad)?;
        let table = table(2).or_else(|| table(11));
        let symbols = match table {
            Some(table) => e.symbols(table).map_err(bad)?,
            None => Vec::new(),
        };
        for (i, s) in symbols.iter().enumerate().skip(1) {
            if s.name.is_empty()
                || matches!(s.shndx, 0 | 0xfff2)
                || matches!(s.kind(), 3 | 4)
                || s.mapping()
            {
                continue;
            }
            let placed = usize::from(s.shndx) < e.sections.len();
            let mut name = s.name.to_vec();
            if let Some(version) = table.and_then(|t| versions.symbol(t, i)) {
                version.suffix(&mut name, true);
            }
            labels.push(Label {
                name,
                value: s.value.wrapping_add(match placed && e.kind == 1 {
                    // --adjust-vma moves the sections of a linked file, not its symbols.
                    true => v.adjust,
                    false => 0,
                }),
                size: s.size,
                section: s.shndx.into(),
                class: match s.kind() {
                    2 => Class::Function,
                    1 => Class::Object,
                    _ => Class::Other,
                },
                rank: match s.bind() {
                    0 => 2,
                    2 => 1,
                    _ => 0,
                },
                synthetic: false,
            });
        }
        for s in e.synthetic().map_err(bad)? {
            labels.push(Label {
                name: s.name,
                value: s.value.wrapping_add(v.adjust),
                size: 0,
                section: s.shndx.into(),
                class: Class::Function,
                rank: 0,
                synthetic: true,
            });
        }
        labels.sort_by(|a, b| {
            let key = |l: &Label| (l.value, l.class, l.rank, Reverse(l.size));
            let bare = |l: &Label| {
                l.name
                    .iter()
                    .position(|b| *b == b'@')
                    .unwrap_or(l.name.len())
            };
            key(a)
                .cmp(&key(b))
                .then_with(|| a.name[..bare(a)].cmp(&b.name[..bare(b)]))
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(Self {
            all: labels,
            dynamic: table.is_some_and(|t| t.kind == 11),
        })
    }

    /// The labels of a section, by address.
    pub fn of(&self, section: usize) -> impl Iterator<Item = &Label> {
        self.all.iter().filter(move |l| l.section == section)
    }

    /// The symbol that names an address, as seen from a section. An unlinked object's
    /// sections all start at zero, so its symbols count in their own section only.
    /// A heading names a place in the section itself, whatever comes before it.
    pub fn find<'a>(
        &'a self,
        v: &View<'a, '_>,
        address: u64,
        section: usize,
        heading: bool,
    ) -> Option<Place<'a>> {
        let base = |s: &Section| if v.e.kind == 1 { v.base(s) } else { s.addr };
        let inside = |s: &Section| address.wrapping_sub(base(s)) < s.size;
        let home = if v.e.kind == 1 || heading || inside(&v.e.sections[section]) {
            Some(section)
        } else {
            v.e.sections
                .iter()
                .position(|s| s.flags & 2 != 0 && inside(s))
        };
        // A stripped file's few symbols name the addresses of any section.
        if self.dynamic {
            let own = nearest(self.of(section), address);
            let placed = self.all.iter().filter(|l| l.section != 0xfff1);
            let place = match own.filter(|p| home == Some(section) && (heading || !p.before)) {
                Some(place) => Some(place),
                None if heading => None,
                None => nearest(placed, address).filter(|p| !p.before),
            };
            if place.is_some() {
                return place;
            }
        }
        if let Some(home) = home {
            let s = &v.e.sections[home];
            let place = nearest(self.of(home), address);
            // The start of the procedure linkage table has no entry to go by.
            let entry = |p: &Place| p.label.is_some_and(|l| l.synthetic);
            if let Some(place) = place.filter(|p| !(p.before && entry(p))) {
                return Some(place);
            }
            if inside(s) || heading || self.all.is_empty() {
                return Some(Place {
                    name: s.name,
                    offset: address.wrapping_sub(base(s)),
                    before: false,
                    label: None,
                });
            }
        }
        nearest(self.all.iter(), address)
    }

    /// The function around an address, without the help of debugging data.
    pub fn function(&self, address: u64, section: usize) -> Option<&Label> {
        let code = self
            .of(section)
            .filter(|l| l.class != Class::Object && !l.synthetic);
        nearest(code, address)?.label.filter(|l| l.value <= address)
    }
}

/// The last label at or before an address, or the first one after it.
fn nearest<'a>(labels: impl Iterator<Item = &'a Label>, address: u64) -> Option<Place<'a>> {
    let mut best: Option<&Label> = None;
    for l in labels {
        match best {
            Some(b) if l.value > address || l.value == b.value => {
                if l.value > address {
                    break;
                }
            }
            _ => best = Some(l),
        }
    }
    best.map(|l| Place {
        name: &l.name,
        offset: l.value.abs_diff(address),
        before: l.value > address,
        label: Some(l),
    })
}

/// The name of a relocation's symbol, with its version if the file has versions.
pub fn relocated(e: &Elf, versions: &Versions, r: &Relocation) -> Vec<u8> {
    let Some(symbol) = &r.symbol else {
        return b"*ABS*".to_vec();
    };
    if symbol.kind() == 3 {
        return e.section_name(symbol.shndx).to_vec();
    }
    let mut name = symbol.name.to_vec();
    if e.kind != 1 {
        let index = (r.info >> 32) as usize;
        let raw = e
            .sections
            .iter()
            .find(|s| s.kind == 11)
            .and_then(|table| versions.symbol_index(table, index));
        if let Some(raw) = raw {
            match versions.lookup(raw) {
                Some(version) => version.suffix(&mut name, false),
                None => name.extend(b"@Base"),
            }
        }
    }
    name
}
