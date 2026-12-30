//! The tables, chains, rules, and sets of nftables, and the steps that change
//! them.
//!
//! A `Ruleset` never changes once packets run it. A batch of messages works on
//! a `Draft`, which shares with the ruleset what it does not touch, and
//! `Draft::finish` makes the next ruleset of it, whole, or nothing at all.
//!
//! What `run.rs` relies on is settled here: a rule goes only to a chain that is
//! there and on no hook, no way from a hook goes in a circle or deeper than
//! `DEPTH`, no packet can meet more than `WORK` rules at a hook, and what a rule
//! does can be done at each hook that leads to it.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cmp::Reverse;
use core::sync::atomic::{AtomicU64, Ordering};

use super::expr::{
    read_list, Base, Expr, Named, Names, Scope, Verdict, Written, DISGUISES, MASQUERADES, NAME, REDIRECTS, REGISTERS,
    REJECTS, USERDATA,
};
use super::set::{self, Element, New, Set};
use super::wire::{copied, Attribute, Attributes, Fault};
use crate::syscall::errno::{
    EBUSY, EEXIST, EINVAL, EMLINK, ENOENT, ENOMEM, ENOSPC, EOPNOTSUPP, ERANGE,
};

/// How many chains a packet can be in at once.
pub const DEPTH: usize = 16;
/// The most rules that one packet can meet at one hook.
const WORK: u64 = 1 << 18;
// The most that all tables have together.
const TABLES: usize = 256;
const CHAINS: usize = 4096;
const SETS: usize = 8192;
const RULES: usize = 1 << 15;
const ALL_EXPRESSIONS: usize = 1 << 18;
const ELEMENTS: usize = 1 << 18;

// Families of a table (the libc crate's NFPROTO_*).
pub const INET: u8 = 1;
pub const IPV4: u8 = 2;
pub const IPV6: u8 = 10;

/// A message's flags (netlink(7)).
const REPLACE: u16 = 0x100;
const EXCLUSIVE: u16 = 0x200;
const APPEND: u16 = 0x800;

/// Where packets pass, by the numbers of the hooks of `inet`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hook {
    /// All that comes, before its way is chosen.
    Prerouting = 0,
    Input = 1,
    /// From one host to another.
    Forward = 2,
    Output = 3,
    /// All that leaves.
    Postrouting = 4,
}

impl Hook {
    /// What the rules of its chains, which translate with `nat`, can do.
    fn can(self, nat: bool) -> u8 {
        let rejects = if self == Self::Postrouting { 0 } else { REJECTS };
        rejects
            | match self {
                Self::Prerouting | Self::Output if nat => REDIRECTS,
                Self::Input if nat => DISGUISES,
                Self::Postrouting if nat => DISGUISES | MASQUERADES,
                _ => 0,
            }
    }
}

/// The priorities before which connections are not known yet, and at which
/// destinations and sources are translated, whatever is a chain's of type nat
/// (nft(8), "CHAINS", and by experiment).
const TRACKING: i32 = -200;
const DESTINATIONS: i32 = -100;
const SOURCES: i32 = 100;

/// A table that does nothing for now.
const DORMANT: u32 = 1;

#[derive(Debug)]
pub struct Table {
    pub family: u8,
    pub name: Vec<u8>,
    pub handle: u64,
    pub flags: u32,
    pub userdata: Vec<u8>,
    /// The next handle of what is in it. A step that fails uses them up too.
    handles: Arc<AtomicU64>,
    /// The places of its chains and sets, oldest first.
    pub chains: Vec<u32>,
    pub sets: Vec<u32>,
}

/// What makes a chain begin at a hook.
#[derive(Clone, Copy, Debug)]
pub struct Start {
    pub hook: Hook,
    /// It sees the first packet of a connection alone, to translate it.
    pub nat: bool,
    pub priority: i32,
    /// What becomes of a packet that no rule decides on.
    pub drops: bool,
    /// Of two with one priority, the younger is first.
    age: u64,
}

#[derive(Debug)]
pub struct Chain {
    pub name: Vec<u8>,
    pub handle: u64,
    pub userdata: Vec<u8>,
    pub start: Option<Start>,
    pub rules: Vec<Arc<Rule>>,
}

#[derive(Debug)]
pub struct Rule {
    pub handle: u64,
    pub userdata: Vec<u8>,
    pub exprs: Vec<Expr>,
    /// It goes to another chain, or looks into a map that may.
    leads: bool,
    /// `Expr::needs` of all of them.
    needs: u8,
}

#[derive(Debug, Default)]
pub struct Ruleset {
    pub generation: u32,
    pub tables: Vec<Arc<Table>>,
    /// By their places, which stay while they are there.
    chains: Vec<Option<Arc<Chain>>>,
    sets: Vec<Option<Arc<Set>>>,
    /// The chains at each hook, for IPv4 and IPv6.
    starts: [[Starts; 2]; 5],
    /// Whether a rule asks for the connection of a packet, or can translate it.
    pub tracks: bool,
    pub translates: bool,
    /// Whether one asks for what `Expr::asks` tells of.
    pub asks: bool,
    /// The most bytes that rules read from the network and the transport
    /// header's beginning.
    pub reach: [usize; 2],
}

/// The chains at a hook in their order.
#[derive(Debug, Default)]
pub struct Starts {
    list: Vec<u32>,
    /// Where those end that know no connection, and where those that translate
    /// begin and end.
    ends: [usize; 3],
}

impl Starts {
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Those that know no connection.
    pub fn raw(&self) -> &[u32] {
        &self.list[..self.ends[0]]
    }

    /// Those before packets are translated, those that say how, and the others.
    pub fn before(&self) -> &[u32] {
        &self.list[self.ends[0]..self.ends[1]]
    }

    pub fn nat(&self) -> &[u32] {
        &self.list[self.ends[1]..self.ends[2]]
    }

    pub fn after(&self) -> &[u32] {
        &self.list[self.ends[2]..]
    }
}

/// An object to change, a copy when others have it too.
fn own<T>(shared: &mut Arc<T>, copy: impl FnOnce(&T) -> Result<T, i32>) -> Result<&mut T, i32> {
    if Arc::get_mut(shared).is_none() {
        *shared = Arc::try_new(copy(shared)?).map_err(|_| ENOMEM)?;
    }
    Arc::get_mut(shared).ok_or(ENOMEM)
}

fn cloned<T: Clone>(list: &[T], more: usize) -> Result<Vec<T>, i32> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(list.len() + more).map_err(|_| ENOMEM)?;
    copy.extend_from_slice(list);
    Ok(copy)
}

fn push<T>(list: &mut Vec<T>, item: T) -> Result<(), i32> {
    list.try_reserve(1).map_err(|_| ENOMEM)?;
    list.push(item);
    Ok(())
}

/// Put `item` in the first free place, of at most `most`.
fn place<T>(list: &mut Vec<Option<Arc<T>>>, item: T, most: usize) -> Result<u32, i32> {
    let item = Arc::try_new(item).map_err(|_| ENOMEM)?;
    if let Some(at) = list.iter().position(Option::is_none) {
        list[at] = Some(item);
        return Ok(at as u32);
    }
    if list.len() == most {
        return Err(ENOSPC);
    }
    push(list, Some(item))?;
    Ok(list.len() as u32 - 1)
}

impl Table {
    fn copy(&self) -> Result<Self, i32> {
        Ok(Self {
            name: copied(&self.name)?,
            userdata: copied(&self.userdata)?,
            handles: self.handles.clone(),
            chains: cloned(&self.chains, 1)?,
            sets: cloned(&self.sets, 1)?,
            ..*self
        })
    }

    fn next_handle(&self) -> u64 {
        self.handles.fetch_add(1, Ordering::Relaxed)
    }
}

impl Chain {
    fn copy(&self) -> Result<Self, i32> {
        Ok(Self {
            name: copied(&self.name)?,
            userdata: copied(&self.userdata)?,
            rules: cloned(&self.rules, 1)?,
            ..*self
        })
    }
}

impl Ruleset {
    pub fn chain(&self, at: u32) -> Option<&Arc<Chain>> {
        self.chains.get(at as usize)?.as_ref()
    }

    pub fn set(&self, at: u32) -> Option<&Arc<Set>> {
        self.sets.get(at as usize)?.as_ref()
    }

    /// The chains that begin where a packet is.
    pub fn starts(&self, hook: Hook, v6: bool) -> &Starts {
        &self.starts[hook as usize][usize::from(v6)]
    }

    pub fn next_generation(&self) -> u32 {
        self.generation.wrapping_add(1).max(1)
    }

    /// Another with the same in it.
    fn copy(&self) -> Result<Self, i32> {
        Ok(Self {
            generation: self.generation,
            tables: cloned(&self.tables, 1)?,
            chains: cloned(&self.chains, 1)?,
            sets: cloned(&self.sets, 1)?,
            ..Self::default()
        })
    }

    pub fn table(&self, family: u8, name: &[u8]) -> Option<usize> {
        self.tables.iter().position(|table| table.family == family && table.name == name)
    }

    pub fn chain_in(&self, table: &Table, name: &[u8]) -> Option<u32> {
        table.chains.iter().copied().find(|&at| self.chain(at).is_some_and(|chain| chain.name == name))
    }

    pub fn set_in(&self, table: &Table, name: &[u8]) -> Option<u32> {
        table.sets.iter().copied().find(|&at| self.set(at).is_some_and(|set| set.name == name))
    }

    /// Call `f` with each chain that `rule` goes to, by itself or by a map.
    fn led(&self, rule: &Rule, f: &mut dyn FnMut(u32) -> Result<(), i32>) -> Result<(), i32> {
        for expr in rule.exprs.iter().filter(|_| rule.leads) {
            match expr {
                Expr::Verdict(verdict) => verdict.target().map_or(Ok(()), &mut *f)?,
                Expr::Lookup { set, map: true, .. } => {
                    if let Some(set) = self.set(*set) {
                        set.targets().try_for_each(&mut *f)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// How many times each chain is gone to, and each set looked into, by the
    /// rules and maps of `table`: the chains' and then the sets' counts.
    pub fn uses(&self, table: &Table) -> Result<[Vec<u32>; 2], i32> {
        let zeros = |len| {
            let mut list = Vec::new();
            list.try_reserve_exact(len).map_err(|_| ENOMEM)?;
            list.resize(len, 0u32);
            Ok::<_, i32>(list)
        };
        let mut uses = [zeros(self.chains.len())?, zeros(self.sets.len())?];
        for chain in table.chains.iter().filter_map(|&at| self.chain(at)) {
            for expr in chain.rules.iter().flat_map(|rule| &rule.exprs) {
                match expr {
                    Expr::Verdict(verdict) => {
                        if let Some(target) = verdict.target() {
                            uses[0][target as usize] += 1;
                        }
                    }
                    Expr::Lookup { set, .. } => uses[1][*set as usize] += 1,
                    _ => {}
                }
            }
        }
        for set in table.sets.iter().filter_map(|&at| self.set(at)) {
            for target in set.targets() {
                uses[0][target as usize] += 1;
            }
        }
        Ok(uses)
    }

    /// Follow every way from the hooks of `table`. EMLINK for one that goes in
    /// a circle, too deep, or past too many rules, and EOPNOTSUPP for one to a
    /// rule that does what cannot be done there.
    fn follow(&self, table: &Table) -> Result<(), i32> {
        let mut known = Vec::new();
        known.try_reserve_exact(self.chains.len()).map_err(|_| ENOMEM)?;
        known.resize(self.chains.len(), Way::Unknown);
        for &at in &table.chains {
            if let Some(start) = self.chain(at).and_then(|chain| chain.start) {
                let (_, _, needs) = self.way(at, 0, &mut known)?;
                if needs & !start.hook.can(start.nat) != 0 {
                    return Err(EOPNOTSUPP);
                }
            }
        }
        Ok(())
    }

    /// The depth and the work of what is behind a chain, which `depth` others
    /// lead to, and what its rules need.
    fn way(&self, at: u32, depth: usize, known: &mut [Way]) -> Result<(usize, u64, u8), i32> {
        match known[at as usize] {
            Way::Known(height, work, needs) if depth + height < DEPTH => return Ok((height, work, needs)),
            Way::Unknown if depth < DEPTH => {}
            _ => return Err(EMLINK),
        }
        known[at as usize] = Way::Open;
        let chain = self.chain(at).ok_or(EINVAL)?;
        let (mut height, mut work, mut needs) = (0, chain.rules.len() as u64, 0);
        for rule in &chain.rules {
            needs |= rule.needs;
            // A map leads to one of its chains, but the sum is a bound as well.
            self.led(rule, &mut |target| {
                let (deeper, more, others) = self.way(target, depth + 1, known)?;
                height = height.max(deeper + 1);
                needs |= others;
                work += more;
                if work > WORK { Err(EMLINK) } else { Ok(()) }
            })?;
        }
        if work > WORK {
            return Err(EMLINK);
        }
        known[at as usize] = Way::Known(height, work, needs);
        Ok((height, work, needs))
    }

    /// Settle what packets need to know: which chains begin where, and what
    /// their rules read.
    fn settle(&mut self) -> Result<(), i32> {
        let (mut rules, mut exprs) = (0, 0);
        for chain in self.chains.iter().flatten() {
            rules += chain.rules.len();
            for expr in chain.rules.iter().flat_map(|rule| &rule.exprs) {
                exprs += 1;
                self.tracks |= matches!(expr, Expr::Ct { .. });
                self.asks |= expr.asks();
                self.reach[0] = self.reach[0].max(expr.reach(Base::Network));
                self.reach[1] = self.reach[1].max(expr.reach(Base::Transport));
            }
        }
        let elements: usize = self.sets.iter().flatten().map(|set| set.len()).sum();
        if rules > RULES || exprs > ALL_EXPRESSIONS || elements > ELEMENTS {
            return Err(ENOSPC);
        }
        for table in self.tables.iter().filter(|table| table.flags & DORMANT == 0) {
            for &at in &table.chains {
                let start = self.chains[at as usize].as_ref().and_then(|chain| chain.start);
                let Some(start) = start else { continue };
                self.translates |= start.nat;
                for (v6, other) in [(0, IPV6), (1, IPV4)] {
                    if table.family != other {
                        push(&mut self.starts[start.hook as usize][v6].list, at)?;
                    }
                }
            }
        }
        // Every packet of a connection that is translated is.
        self.tracks |= self.translates;
        let chains = &self.chains;
        let start = |at: u32| chains[at as usize].as_ref().and_then(|chain| chain.start);
        for (hook, starts) in self.starts.iter_mut().enumerate().flat_map(|(hook, two)| two.iter_mut().map(move |one| (hook, one))) {
            let first = [Hook::Prerouting, Hook::Output].iter().any(|first| *first as usize == hook);
            let step = if first { DESTINATIONS } else { SOURCES };
            let place = |at: u32| {
                start(at).map(|start| match start.nat {
                    true => (step, 0, start.priority, Reverse(start.age)),
                    false => (start.priority, 1, 0, Reverse(start.age)),
                })
            };
            starts.list.sort_unstable_by_key(|&at| place(at));
            let count = |before: &dyn Fn(&Start) -> bool| {
                starts.list.iter().filter_map(|&at| start(at)).filter(|start| before(start)).count()
            };
            starts.ends = [
                count(&|start| first && !start.nat && start.priority < TRACKING),
                count(&|start| !start.nat && start.priority < step),
                count(&|start| start.nat || start.priority < step),
            ];
        }
        Ok(())
    }
}

impl Written for Ruleset {
    fn chain_name(&self, place: u32) -> &[u8] {
        self.chain(place).map_or(&[], |chain| &chain.name)
    }

    fn set_name(&self, place: u32) -> &[u8] {
        self.set(place).map_or(&[], |set| &set.name)
    }
}

/// What is known of the chains behind one.
#[derive(Clone, Copy)]
enum Way {
    Unknown,
    /// On the way that is being followed.
    Open,
    Known(usize, u64, u8),
}

/// A change, for who listens.
pub enum Change<'a> {
    Table(&'a Table),
    Chain(&'a Table, &'a Chain),
    Rule(&'a Table, &'a Chain, usize),
    Set(&'a Table, &'a Set),
    Element(&'a Table, &'a Set, &'a [u8], &'a Element),
}

/// What is told of the changes as they are made: whether something is gone,
/// what, and the ruleset that names it.
pub trait Audience {
    fn told(&mut self, gone: bool, change: &Change, names: &Ruleset);
}

/// The next ruleset while a batch makes it.
pub struct Draft {
    pub next: Ruleset,
    /// The numbers that the batch gave its sets and its rules.
    set_ids: Vec<(u32, u32)>,
    rule_ids: Vec<(u32, u64)>,
    /// A way goes in a circle, so no more rules are taken.
    tangled: bool,
    /// The sets of intervals, and the anonymous ones, that the batch changed,
    /// and the number of the message that did.
    touched: Vec<(u32, u32)>,
    message: u32,
    now: u64,
}

/// Which kind of thing a message is about, and what it wants with it. One that
/// destroys does not mind when there is none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    New,
    Delete,
    Destroy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Table,
    Chain,
    Rule,
    Set,
    Elements,
}

/// The handles of tables, which are never used again.
static TABLE_HANDLES: AtomicU64 = AtomicU64::new(1);
/// How many chains there have been.
static AGES: AtomicU64 = AtomicU64::new(0);

/// The names of one table to a rule that is read.
struct Inside<'a> {
    draft: &'a Draft,
    table: &'a Table,
}

impl Names for Inside<'_> {
    fn chain(&self, name: &[u8]) -> Result<u32, Fault> {
        let place = self.draft.next.chain_in(self.table, name).ok_or(ENOENT)?;
        let chain = self.draft.next.chain(place).ok_or(ENOENT)?;
        if chain.start.is_some() { Err(EOPNOTSUPP.into()) } else { Ok(place) }
    }

    fn set(&self, name: &[u8], id: Option<u32>) -> Result<Named, Fault> {
        let by_id = || {
            let (_, place) = *self.draft.set_ids.iter().rev().find(|(number, _)| Some(*number) == id)?;
            self.table.sets.contains(&place).then_some(place)
        };
        let place = self.draft.next.set_in(self.table, name).or_else(by_id).ok_or(ENOENT)?;
        let set = self.draft.next.set(place).ok_or(ENOENT)?;
        if set.bound {
            return Err(EBUSY.into());
        }
        Ok(Named { place, key: set.key_len, map: set.is(set::MAP) })
    }
}

fn userdata(attribute: Option<Attribute>) -> Result<Vec<u8>, Fault> {
    let Some(attribute) = attribute else { return Ok(Vec::new()) };
    if attribute.data.len() > USERDATA {
        return Err(attribute.fault(ERANGE));
    }
    Ok(copied(attribute.data)?)
}

/// The bits of `kinds`, for `Attributes::table`.
const fn known(kinds: &[u32]) -> u32 {
    let (mut bits, mut at) = (0, 0);
    while at < kinds.len() {
        bits |= 1 << kinds[at];
        at += 1;
    }
    bits
}

/// `attribute`'s object is not there: a fault, unless it was to be destroyed.
fn absent(act: Act, attribute: Attribute) -> Result<(), Fault> {
    if act == Act::Destroy { Ok(()) } else { Err(attribute.fault(ENOENT)) }
}

impl Draft {
    /// A copy of `current` to change at `now`, in milliseconds, without the elements
    /// whose time is over.
    pub fn new(current: &Ruleset, now: u64) -> Result<Self, i32> {
        let mut next = current.copy()?;
        for set in next.sets.iter_mut().flatten().filter(|set| set.is_stale(now)) {
            *set = Arc::try_new(set.copy(now)?).map_err(|_| ENOMEM)?;
        }
        Ok(Self {
            next,
            set_ids: Vec::new(),
            rule_ids: Vec::new(),
            tangled: false,
            touched: Vec::new(),
            message: 0,
            now,
        })
    }

    /// Carry out one message of the batch.
    pub fn apply(
        &mut self,
        (kind, act): (Kind, Act),
        flags: u16,
        family: u8,
        message: &[u8],
        audience: &mut dyn Audience,
    ) -> Result<(), Fault> {
        self.message += 1;
        let attributes = Attributes::of(message)?;
        match (kind, act) {
            (Kind::Table, Act::New) => self.new_table(flags, family, attributes, audience),
            (Kind::Chain, Act::New) => self.new_chain(flags, family, attributes, audience),
            (Kind::Rule, Act::New) => self.new_rule(flags, family, attributes, audience),
            (Kind::Set, Act::New) => self.new_set(flags, family, attributes, audience),
            (Kind::Elements, Act::New) => self.new_elements(flags, family, attributes, audience),
            (Kind::Table, _) => self.delete_table(act, family, attributes, audience),
            (Kind::Chain, _) => self.delete_chain(act, family, attributes, audience),
            (Kind::Rule, _) => self.delete_rules(act, family, attributes, audience),
            (Kind::Set, _) => self.delete_set(act, family, attributes, audience),
            (Kind::Elements, _) => self.delete_elements(act, family, attributes, audience),
        }
    }

    /// The next ruleset, or the fault that is in the way of it and the number
    /// of the message that it is of, from 1.
    pub fn finish(mut self) -> Result<Ruleset, (u32, Fault)> {
        for &(place, message) in &self.touched {
            let Some(set) = self.next.set(place) else { continue };
            if set.is(set::ANONYMOUS) && !set.bound {
                return Err((message, EINVAL.into()));
            }
            if set.disorder() {
                return Err((message, EEXIST.into()));
            }
        }
        let last = self.message;
        let at_last = |errno: i32| (last, Fault::from(errno));
        for table in &self.next.tables {
            self.next.follow(table).map_err(at_last)?;
        }
        self.next.settle().map_err(at_last)?;
        self.next.generation = self.next.next_generation();
        Ok(self.next)
    }

    fn table(&self, family: u8, name: Option<Attribute>) -> Result<usize, Fault> {
        let attribute = name.ok_or(EINVAL)?;
        self.next.table(family, attribute.text(NAME)?).ok_or(attribute.fault(ENOENT))
    }

    fn table_mut(&mut self, at: usize) -> Result<&mut Table, i32> {
        own(&mut self.next.tables[at], Table::copy)
    }

    fn chain_mut(&mut self, place: u32) -> Result<&mut Chain, i32> {
        own(self.next.chains[place as usize].as_mut().ok_or(ENOENT)?, Chain::copy)
    }

    fn set_mut(&mut self, place: u32) -> Result<&mut Set, i32> {
        let now = self.now;
        own(self.next.sets[place as usize].as_mut().ok_or(ENOENT)?, |set| set.copy(now))
    }

    /// Whether the ways from the hooks still end, when they may have changed.
    fn untangled(&mut self, table: usize, changed: bool) -> Result<(), Fault> {
        if changed && !self.tangled {
            match self.next.follow(&self.next.tables[table]) {
                Err(EMLINK) => self.tangled = true,
                followed => followed?,
            }
        }
        if self.tangled { Err(EMLINK.into()) } else { Ok(()) }
    }

    fn new_table(&mut self, flags: u16, family: u8, a: Attributes, audience: &mut dyn Audience) -> Result<(), Fault> {
        let [_, name, state, _, _, _, words] = a.table::<7>(known(&[1, 2, 6]))?;
        let name = name.ok_or(EINVAL)?;
        if !matches!(family, INET | IPV4 | IPV6) {
            return Err(EOPNOTSUPP.into());
        }
        let state = state.map(|state| state.u32()).transpose()?;
        if state.unwrap_or(0) & !DORMANT != 0 {
            return Err(EOPNOTSUPP.into());
        }
        if let Some(at) = self.next.table(family, name.text(NAME)?) {
            if flags & EXCLUSIVE != 0 {
                return Err(name.fault(EEXIST));
            }
            if state.is_some_and(|state| state != self.next.tables[at].flags) {
                let table = self.table_mut(at)?;
                table.flags = state.unwrap_or(0);
                audience.told(false, &Change::Table(&self.next.tables[at]), &self.next);
            }
            return Ok(());
        }
        if self.next.tables.len() == TABLES {
            return Err(ENOSPC.into());
        }
        let table = Table {
            family,
            name: copied(name.text(NAME)?)?,
            handle: TABLE_HANDLES.fetch_add(1, Ordering::Relaxed),
            flags: state.unwrap_or(0),
            userdata: userdata(words)?,
            handles: Arc::try_new(AtomicU64::new(1)).map_err(|_| ENOMEM)?,
            chains: Vec::new(),
            sets: Vec::new(),
        };
        let table = Arc::try_new(table).map_err(|_| ENOMEM)?;
        audience.told(false, &Change::Table(&table), &self.next);
        Ok(push(&mut self.next.tables, table)?)
    }

    fn delete_table(&mut self, act: Act, family: u8, a: Attributes, audience: &mut dyn Audience) -> Result<(), Fault> {
        let [_, name, _, _, handle] = a.table::<5>(known(&[1, 4]))?;
        let Some(key) = handle.or(name) else {
            // Without a name it is all of the family, or all there are.
            while let Some(at) = self.next.tables.iter().position(|table| family == 0 || table.family == family) {
                self.drop_table(at, audience)?;
            }
            return Ok(());
        };
        let found = match handle {
            Some(handle) => {
                let handle = handle.u64()?;
                self.next.tables.iter().position(|table| table.family == family && table.handle == handle)
            }
            None => self.next.table(family, key.text(NAME)?),
        };
        match found {
            Some(at) => self.drop_table(at, audience),
            None => absent(act, key),
        }
    }

    fn drop_table(&mut self, at: usize, audience: &mut dyn Audience) -> Result<(), Fault> {
        let mut table = self.next.tables.remove(at);
        for &place in &table.chains {
            if let Some(chain) = self.next.chain(place) {
                for (index, rule) in chain.rules.iter().enumerate() {
                    audience.told(true, &Change::Rule(&table, chain, index), &self.next);
                    // Then the sets that are its own.
                    for expr in &rule.exprs {
                        let Expr::Lookup { set, .. } = expr else { continue };
                        if let Some(set) = self.next.set(*set).filter(|set| set.is(set::ANONYMOUS)) {
                            audience.told(true, &Change::Set(&table, set), &self.next);
                        }
                    }
                }
            }
        }
        for &place in &table.sets {
            if let Some(set) = self.next.set(place).filter(|set| !set.is(set::ANONYMOUS)) {
                audience.told(true, &Change::Set(&table, set), &self.next);
            }
        }
        for &place in &table.chains {
            if let Some(chain) = self.next.chain(place) {
                audience.told(true, &Change::Chain(&table, chain), &self.next);
            }
        }
        for &place in &table.sets {
            self.next.sets[place as usize] = None;
        }
        for &place in &table.chains {
            self.next.chains[place as usize] = None;
        }
        let table = own(&mut table, Table::copy)?;
        (table.chains, table.sets) = (Vec::new(), Vec::new());
        audience.told(true, &Change::Table(table), &self.next);
        Ok(())
    }

    /// The hook and the priority in `attribute`.
    fn hook(attribute: Attribute) -> Result<(Hook, i32), Fault> {
        let [_, number, priority] = attribute.nested().table::<3>(known(&[1, 2]))?;
        let hook = match number.ok_or(EINVAL)?.u32()? {
            0 => Hook::Prerouting,
            1 => Hook::Input,
            2 => Hook::Forward,
            3 => Hook::Output,
            4 => Hook::Postrouting,
            // Packets are not filtered there.
            _ => return Err(EOPNOTSUPP.into()),
        };
        Ok((hook, priority.ok_or(EINVAL)?.u32()? as i32))
    }

    fn new_chain(&mut self, flags: u16, family: u8, a: Attributes, audience: &mut dyn Audience) -> Result<(), Fault> {
        let [_, table, handle, name, hook, policy, _, kind, _, _, mode, _, words] =
            a.table::<13>(known(&[1, 2, 3, 4, 5, 7, 10, 12]))?;
        let at = self.table(family, table)?;
        let drops = match policy.map(|policy| policy.u32()).transpose()? {
            None => None,
            Some(code @ (0 | 1)) => Some(code == 0),
            Some(_) => return Err(EINVAL.into()),
        };
        // The flag of a chain on a hook, and no other: one inside a rule has
        // that too.
        if let Some(mode) = mode.filter(|mode| !matches!(mode.u32(), Ok(0 | 1))) {
            return Err(mode.fault(EOPNOTSUPP));
        }
        if let Some(handle) = handle {
            if hook.or(policy).or(kind).is_some() {
                return Err(EOPNOTSUPP.into());
            }
            return self.rename(at, handle, name.ok_or(EINVAL)?, audience);
        }
        let name = name.ok_or(EINVAL)?;
        let nat = match kind.map(|kind| kind.text(NAME)).transpose()? {
            None | Some(b"filter") => false,
            Some(b"nat") => true,
            // Linux says so of a type whose module is missing.
            _ => return Err(kind.map_or(ENOENT.into(), |kind| kind.fault(ENOENT))),
        };
        let hook = hook.map(Self::hook).transpose()?;
        if nat && hook.is_some_and(|(hook, priority)| hook == Hook::Forward || priority <= TRACKING) {
            return Err(EOPNOTSUPP.into());
        }
        if let Some(place) = self.next.chain_in(&self.next.tables[at], name.text(NAME)?) {
            if flags & EXCLUSIVE != 0 {
                return Err(name.fault(EEXIST));
            }
            let start = self.next.chain(place).and_then(|chain| chain.start);
            if hook.is_some() && hook != start.map(|start| (start.hook, start.priority)) {
                return Err(if start.is_some() { EOPNOTSUPP.into() } else { name.fault(EEXIST) });
            }
            if kind.is_some() && start.is_some_and(|start| start.nat != nat) {
                return Err(name.fault(EEXIST));
            }
            if let Some(drops) = drops {
                let mut start = start.ok_or(policy.map_or(EOPNOTSUPP.into(), |policy| policy.fault(EOPNOTSUPP)))?;
                start.drops = drops;
                self.chain_mut(place)?.start = Some(start);
            }
            self.tell_chain(false, at, place, audience);
            return Ok(());
        }
        if let (Some(policy), None) = (policy, hook) {
            return Err(policy.fault(EOPNOTSUPP));
        }
        let text = name.text(NAME)?;
        if text.is_empty() {
            return Err(name.fault(EINVAL));
        }
        let start = hook.map(|(hook, priority)| Start {
            hook,
            nat,
            priority,
            drops: drops.unwrap_or(false),
            age: AGES.fetch_add(1, Ordering::Relaxed),
        });
        let (name, userdata) = (copied(text)?, userdata(words)?);
        let handle = self.next.tables[at].next_handle();
        let place = place(&mut self.next.chains, Chain { name, handle, userdata, start, rules: Vec::new() }, CHAINS)?;
        push(&mut self.table_mut(at)?.chains, place)?;
        self.tell_chain(false, at, place, audience);
        Ok(())
    }

    fn rename(&mut self, at: usize, handle: Attribute, name: Attribute, audience: &mut dyn Audience) -> Result<(), Fault> {
        let place = self.chain_of(at, handle)?.ok_or(handle.fault(ENOENT))?;
        let text = name.text(NAME)?;
        if text.is_empty() {
            return Err(name.fault(EINVAL));
        }
        if self.next.chain_in(&self.next.tables[at], text).is_some_and(|other| other != place) {
            return Err(EEXIST.into());
        }
        self.chain_mut(place)?.name = copied(text)?;
        self.tell_chain(false, at, place, audience);
        Ok(())
    }

    fn tell_chain(&self, gone: bool, at: usize, place: u32, audience: &mut dyn Audience) {
        if let Some(chain) = self.next.chain(place) {
            audience.told(gone, &Change::Chain(&self.next.tables[at], chain), &self.next);
        }
    }

    /// The chain with the handle in an attribute.
    fn chain_of(&self, at: usize, handle: Attribute) -> Result<Option<u32>, Fault> {
        let handle = handle.u64()?;
        let mut chains = self.next.tables[at].chains.iter().copied();
        Ok(chains.find(|&place| self.next.chain(place).is_some_and(|chain| chain.handle == handle)))
    }

    fn delete_chain(&mut self, act: Act, family: u8, a: Attributes, audience: &mut dyn Audience) -> Result<(), Fault> {
        let [_, table, handle, name] = a.table::<4>(known(&[1, 2, 3]))?;
        let Ok(at) = self.table(family, table) else { return absent(act, table.ok_or(EINVAL)?) };
        let key = handle.or(name).ok_or(EINVAL)?;
        let found = match handle {
            Some(handle) => self.chain_of(at, handle)?,
            None => self.next.chain_in(&self.next.tables[at], key.text(NAME)?),
        };
        let Some(place) = found else { return absent(act, key) };
        // Its own rules do not hold it.
        self.flush_chain(at, place, audience)?;
        let [chains, _] = self.next.uses(&self.next.tables[at])?;
        if chains[place as usize] != 0 {
            return Err(key.fault(EBUSY));
        }
        self.tell_chain(true, at, place, audience);
        self.table_mut(at)?.chains.retain(|&other| other != place);
        self.next.chains[place as usize] = None;
        Ok(())
    }

    fn new_rule(&mut self, flags: u16, family: u8, a: Attributes, audience: &mut dyn Audience) -> Result<(), Fault> {
        let [_, table, chain, handle, exprs, _, position, words, _, id, position_id] =
            a.table::<11>(known(&[1, 2, 3, 4, 6, 7, 9, 10]))?;
        let at = self.table(family, table)?;
        let chain = chain.ok_or(EINVAL)?;
        let place = self.next.chain_in(&self.next.tables[at], chain.text(NAME)?).ok_or(chain.fault(ENOENT))?;
        let index_of = |draft: &Self, handle: u64| {
            draft.next.chain(place).and_then(|chain| chain.rules.iter().position(|rule| rule.handle == handle))
        };
        let replaced = match handle {
            Some(handle) => {
                let index = index_of(self, handle.u64()?).ok_or(handle.fault(ENOENT))?;
                if flags & EXCLUSIVE != 0 {
                    return Err(handle.fault(EEXIST));
                }
                if flags & REPLACE == 0 {
                    return Err(EOPNOTSUPP.into());
                }
                Some((index, handle.u64()?))
            }
            None => None,
        };
        let handle = replaced.map_or_else(|| self.next.tables[at].next_handle(), |(_, handle)| handle);
        let len = self.next.chain(place).map_or(0, |chain| chain.rules.len());
        let before = match (position, position_id) {
            (Some(position), _) => Some(position.u64()?),
            (None, Some(id)) => {
                let id = id.u32()?;
                let known = self.rule_ids.iter().rev().find(|(number, _)| *number == id);
                Some(known.ok_or(ENOENT)?.1)
            }
            (None, None) => None,
        };
        let index = match (replaced, before) {
            (Some((index, _)), _) => index,
            (None, Some(before)) => index_of(self, before).ok_or(ENOENT)? + usize::from(flags & APPEND != 0),
            (None, None) if flags & APPEND != 0 => len,
            (None, None) => 0,
        };
        let inside = Inside { draft: self, table: &self.next.tables[at] };
        let exprs = exprs.map_or(Ok(Vec::new()), |exprs| read_list(exprs, &mut Scope::new(&inside)))?;
        let leads = exprs.iter().any(|expr| match expr {
            Expr::Verdict(verdict) => verdict.target().is_some(),
            Expr::Lookup { map, .. } => *map,
            _ => false,
        });
        let needs = exprs.iter().fold(0, |all, expr| all | expr.needs());
        let rule = Rule { handle, userdata: userdata(words)?, exprs, leads, needs };
        let rule = Arc::try_new(rule).map_err(|_| ENOMEM)?;
        // A set without a name is this rule's alone from now on.
        for expr in &rule.exprs {
            let Expr::Lookup { set: used, .. } = expr else { continue };
            if self.next.set(*used).is_some_and(|set| set.is(set::ANONYMOUS)) {
                let set = self.set_mut(*used)?;
                if core::mem::replace(&mut set.bound, true) {
                    return Err(EBUSY.into());
                }
            }
        }
        if let Some((index, _)) = replaced {
            self.drop_rules(at, place, index..index + 1, audience)?;
        }
        let rules = &mut self.chain_mut(place)?.rules;
        rules.try_reserve(1).map_err(|_| ENOMEM)?;
        rules.insert(index, rule);
        if let Some(id) = id {
            push(&mut self.rule_ids, (id.u32()?, handle))?;
        }
        if let Some(chain) = self.next.chain(place) {
            audience.told(false, &Change::Rule(&self.next.tables[at], chain, index), &self.next);
        }
        self.untangled(at, leads || needs != 0)
    }

    fn flush_chain(&mut self, at: usize, place: u32, audience: &mut dyn Audience) -> Result<(), Fault> {
        let len = self.next.chain(place).map_or(0, |chain| chain.rules.len());
        self.drop_rules(at, place, 0..len, audience)
    }

    /// Take out rules of a chain, and the sets that are theirs alone.
    fn drop_rules(
        &mut self,
        at: usize,
        place: u32,
        range: core::ops::Range<usize>,
        audience: &mut dyn Audience,
    ) -> Result<(), Fault> {
        if range.is_empty() {
            return Ok(());
        }
        if let Some(chain) = self.next.chain(place) {
            for index in range.clone() {
                audience.told(true, &Change::Rule(&self.next.tables[at], chain, index), &self.next);
            }
        }
        // The rules are held until their sets are gone.
        let mut gone = Vec::new();
        gone.try_reserve_exact(range.len()).map_err(|_| ENOMEM)?;
        gone.extend(self.chain_mut(place)?.rules.drain(range));
        for expr in gone.iter().flat_map(|rule| &rule.exprs) {
            let Expr::Lookup { set: used, .. } = expr else { continue };
            if self.next.set(*used).is_some_and(|set| set.is(set::ANONYMOUS)) {
                self.drop_set(at, *used, audience)?;
            }
        }
        Ok(())
    }

    fn delete_rules(&mut self, act: Act, family: u8, a: Attributes, audience: &mut dyn Audience) -> Result<(), Fault> {
        let [_, table, chain, handle] = a.table::<4>(known(&[1, 2, 3]))?;
        let Ok(at) = self.table(family, table) else { return absent(act, table.ok_or(EINVAL)?) };
        let Some(chain) = chain else {
            for place in cloned(&self.next.tables[at].chains, 0)? {
                self.flush_chain(at, place, audience)?;
            }
            return Ok(());
        };
        let Some(place) = self.next.chain_in(&self.next.tables[at], chain.text(NAME)?) else { return absent(act, chain) };
        let Some(handle) = handle else { return self.flush_chain(at, place, audience) };
        let number = handle.u64()?;
        let index = self.next.chain(place).and_then(|chain| chain.rules.iter().position(|rule| rule.handle == number));
        match index {
            Some(index) => self.drop_rules(at, place, index..index + 1, audience),
            None => absent(act, handle),
        }
    }

    /// The name in `name`, whose "%d" stands for the first number that is free.
    fn set_name(&self, table: &Table, name: &[u8]) -> Result<Vec<u8>, i32> {
        let stem = name.strip_suffix(b"%d").ok_or(EINVAL)?;
        let number = |set: &Arc<Set>| {
            let digits = set.name.strip_prefix(stem)?;
            core::str::from_utf8(digits).ok()?.parse::<usize>().ok()
        };
        let mut used = Vec::new();
        used.try_reserve_exact(table.sets.len() + 1).map_err(|_| ENOMEM)?;
        used.resize(table.sets.len() + 1, false);
        for number in table.sets.iter().filter_map(|&at| number(self.next.set(at)?)) {
            if let Some(used) = used.get_mut(number) {
                *used = true;
            }
        }
        let free = used.iter().position(|used| !used).unwrap_or(table.sets.len());
        let mut digits = [0; 20];
        let (mut at, mut rest) = (digits.len(), free);
        loop {
            at -= 1;
            digits[at] = b'0' + (rest % 10) as u8;
            rest /= 10;
            if rest == 0 {
                break;
            }
        }
        let mut whole = Vec::new();
        whole.try_reserve_exact(stem.len() + digits.len() - at).map_err(|_| ENOMEM)?;
        whole.extend_from_slice(stem);
        whole.extend_from_slice(&digits[at..]);
        Ok(whole)
    }

    fn new_set(&mut self, flags: u16, family: u8, a: Attributes, audience: &mut dyn Audience) -> Result<(), Fault> {
        const KNOWN: u32 = known(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14]);
        let [_, table, name, state, key_type, key_len, data_type, _, policy, about, id, timeout, collect, words, _] =
            a.table::<15>(KNOWN)?;
        let at = self.table(family, table)?;
        let name = name.ok_or(EINVAL)?;
        let id = id.ok_or(EINVAL)?.u32()?;
        let state = state.map_or(Ok(0), |state| state.u32())?;
        // Sets that rules fill, of objects, and with expressions of their own.
        if state & !(set::ANONYMOUS | set::CONSTANT | set::INTERVAL | set::MAP | set::TIMEOUT | set::CONCAT) != 0 {
            return Err(EOPNOTSUPP.into());
        }
        let key_len = key_len.ok_or(EINVAL)?.u32()? as usize;
        if !(1..=REGISTERS).contains(&key_len) {
            return Err(EINVAL.into());
        }
        // Intervals of several values at once are another kind of set.
        if state & set::INTERVAL != 0 && state & set::CONCAT != 0 {
            return Err(EOPNOTSUPP.into());
        }
        let data_type = match (state & set::MAP != 0, data_type) {
            (false, None) => 0,
            (true, Some(kind)) => {
                // Only maps to verdicts are here.
                Some(kind.u32()?).filter(|kind| *kind == VERDICT_TYPE).ok_or(EOPNOTSUPP)?
            }
            _ => return Err(EINVAL.into()),
        };
        let time = |time: Option<Attribute>| time.map_or(Ok(0), |time| time.u64());
        let collect_ms = collect.map_or(Ok(0), |collect| collect.u32())?;
        if state & set::TIMEOUT == 0 && (time(timeout)? != 0 || collect_ms != 0) {
            return Err(EINVAL.into());
        }
        let size = match about {
            Some(about) => {
                let [_, size, _] = about.nested().table::<3>(known(&[1, 2]))?;
                size.map_or(Ok(0), |size| size.u32())?
            }
            None => 0,
        };
        let text = name.text(NAME)?;
        if state & set::ANONYMOUS == 0 {
            if text.is_empty() {
                return Err(name.fault(EINVAL));
            }
            if let Some(place) = self.next.set_in(&self.next.tables[at], text) {
                let same = self.next.set(place).is_some_and(|set| {
                    (set.flags, set.key_type, set.key_len, set.data_type) == (state, key_type.map_or(0, |kind| kind.u32().unwrap_or(0)), key_len, data_type)
                });
                if flags & EXCLUSIVE != 0 || !same {
                    return Err(name.fault(EEXIST));
                }
                let set = self.set_mut(place)?;
                (set.timeout, set.collect) = (time(timeout)?, collect_ms);
                if size != 0 {
                    set.size = size;
                }
                self.tell_set(false, at, place, audience);
                return Ok(push(&mut self.set_ids, (id, place))?);
            }
        }
        let text = if state & set::ANONYMOUS != 0 {
            self.set_name(&self.next.tables[at], text)?
        } else {
            copied(text)?
        };
        let new = Set {
            name: text,
            handle: self.next.tables[at].next_handle(),
            flags: state,
            key_type: key_type.map_or(Ok(0), |kind| kind.u32())?,
            key_len,
            data_type,
            userdata: userdata(words)?,
            policy: policy.map(|policy| policy.u32()).transpose()?,
            timeout: time(timeout)?,
            collect: collect_ms,
            size,
            ..Set::default()
        };
        let place = place(&mut self.next.sets, new, SETS)?;
        push(&mut self.table_mut(at)?.sets, place)?;
        push(&mut self.set_ids, (id, place))?;
        if state & set::ANONYMOUS != 0 {
            push(&mut self.touched, (place, self.message))?;
        }
        self.tell_set(false, at, place, audience);
        Ok(())
    }

    fn tell_set(&self, gone: bool, at: usize, place: u32, audience: &mut dyn Audience) {
        if let Some(set) = self.next.set(place) {
            audience.told(gone, &Change::Set(&self.next.tables[at], set), &self.next);
        }
    }

    fn drop_set(&mut self, at: usize, place: u32, audience: &mut dyn Audience) -> Result<(), i32> {
        self.tell_set(true, at, place, audience);
        self.table_mut(at)?.sets.retain(|&other| other != place);
        self.next.sets[place as usize] = None;
        // The place may be another's before the batch is over.
        self.set_ids.retain(|&(_, other)| other != place);
        self.touched.retain(|&(other, _)| other != place);
        Ok(())
    }

    fn delete_set(&mut self, act: Act, family: u8, a: Attributes, audience: &mut dyn Audience) -> Result<(), Fault> {
        let [_, table, name, _, _, _, _, _, _, _, _, _, _, _, _, _, handle] = a.table::<17>(known(&[1, 2, 16]))?;
        let Ok(at) = self.table(family, table) else { return absent(act, table.ok_or(EINVAL)?) };
        let key = handle.or(name).ok_or(EINVAL)?;
        let found = match handle {
            Some(handle) => {
                let handle = handle.u64()?;
                let mut sets = self.next.tables[at].sets.iter().copied();
                sets.find(|&place| self.next.set(place).is_some_and(|set| set.handle == handle))
            }
            None => self.next.set_in(&self.next.tables[at], key.text(NAME)?),
        };
        let Some(place) = found else { return absent(act, key) };
        let [_, sets] = self.next.uses(&self.next.tables[at])?;
        if sets[place as usize] != 0 {
            return Err(key.fault(EBUSY));
        }
        Ok(self.drop_set(at, place, audience)?)
    }

    /// The table and the set that a message about elements names, and its
    /// elements.
    fn elements<'a>(&self, family: u8, a: Attributes<'a>) -> Result<(usize, u32, Option<Attribute<'a>>), Fault> {
        let [_, table, name, list, id] = a.table::<5>(known(&[1, 2, 3, 4]))?;
        let at = self.table(family, table)?;
        let name = name.ok_or(EINVAL)?;
        let id = id.map(|id| id.u32()).transpose()?;
        let by_id = || {
            let (_, place) = *self.set_ids.iter().rev().find(|(number, _)| Some(*number) == id)?;
            self.next.tables[at].sets.contains(&place).then_some(place)
        };
        let named = self.next.set_in(&self.next.tables[at], name.text(NAME)?);
        Ok((at, named.or_else(by_id).ok_or(name.fault(ENOENT))?, list))
    }

    fn new_elements(&mut self, flags: u16, family: u8, a: Attributes, audience: &mut dyn Audience) -> Result<(), Fault> {
        let (at, place, list) = self.elements(family, a)?;
        let list = list.ok_or(EINVAL)?;
        let set = self.next.set(place).ok_or(ENOENT)?;
        self.changes(at, place, set)?;
        let mut new = Vec::new();
        for attribute in list.nested().each() {
            let attribute = attribute?;
            push(&mut new, self.element(at, set, attribute).map_err(|fault| attribute.fault(fault.errno))?)?;
        }
        let (interval, leads) = (set.is(set::INTERVAL), set.is(set::MAP));
        let new = self.set_mut(place)?.add(new, flags & EXCLUSIVE != 0)?;
        if interval && !new.is_empty() {
            push(&mut self.touched, (place, self.message))?;
        }
        if let Some(set) = self.next.set(place) {
            let table = &self.next.tables[at];
            for New { key, element, .. } in &new {
                let key = key.as_ref().map_or(&[][..], |key| &key[..set.key_len]);
                audience.told(false, &Change::Element(table, set, key, element), &self.next);
            }
        }
        self.untangled(at, leads)
    }

    /// EBUSY for a constant set that rules look into.
    fn changes(&self, at: usize, place: u32, set: &Set) -> Result<(), Fault> {
        if set.is(set::CONSTANT) && self.next.uses(&self.next.tables[at])?[1][place as usize] != 0 {
            return Err(EBUSY.into());
        }
        Ok(())
    }

    /// The element in `attribute` for `set`.
    fn element(&self, at: usize, set: &Set, attribute: Attribute) -> Result<New, Fault> {
        let [_, key, data, flags, timeout, expires, words, _, _] =
            attribute.nested().table::<9>(known(&[1, 2, 3, 4, 5, 6, 8]))?;
        let flags = flags.map_or(Ok(0), |flags| flags.u32())?;
        let end = match flags {
            0 | set::EVERY => false,
            set::END if set.is(set::INTERVAL) => true,
            set::END => return Err(EINVAL.into()),
            _ => return Err(EOPNOTSUPP.into()),
        };
        let key = match (flags == set::EVERY, key) {
            (true, None) => None,
            (false, Some(key)) => Some(Self::key(set, key)?),
            _ => return Err(EINVAL.into()),
        };
        let verdict = match data {
            Some(data) if set.is(set::MAP) && !end => {
                Some(Verdict::read(data, &Inside { draft: self, table: &self.next.tables[at] })?)
            }
            None if !set.is(set::MAP) || end => None,
            _ => return Err(EINVAL.into()),
        };
        if !set.is(set::TIMEOUT) && (timeout.is_some() || expires.is_some()) {
            return Err(EINVAL.into());
        }
        // What cannot be reached is for good.
        const LONGEST: u64 = 1 << 48;
        // 0 says nothing.
        let time = |time: Option<Attribute>| {
            let time = time.map_or(Ok(0), |time| time.u64())?.min(LONGEST);
            Ok::<_, Fault>(Some(time).filter(|time| *time != 0))
        };
        let (timeout, expires) = (time(timeout)?.unwrap_or(set.timeout.min(LONGEST)), time(expires)?);
        if expires.is_some_and(|expires| expires > timeout) {
            return Err(if timeout == 0 { EOPNOTSUPP } else { ERANGE }.into());
        }
        let userdata = match words {
            None => None,
            Some(_) => Some(Arc::try_new(userdata(words)?).map_err(|_| ENOMEM)?),
        };
        let (timeout, until) = if end || timeout == 0 { (0, 0) } else { (timeout, self.now + expires.unwrap_or(timeout)) };
        let element = Element { end, verdict, timeout, expires: until, userdata };
        Ok(New { key, element, expires: expires.is_some() && !end, at: attribute.at })
    }

    /// The key in `attribute`, of the set's length.
    pub fn key(set: &Set, attribute: Attribute) -> Result<set::Key, Fault> {
        let [_, value] = attribute.nested().table::<2>(known(&[1]))?;
        let bytes = value.ok_or(EINVAL)?.data;
        if bytes.len() != set.key_len {
            return Err(EINVAL.into());
        }
        let mut key = [0; REGISTERS];
        key[..bytes.len()].copy_from_slice(bytes);
        Ok(key)
    }

    fn delete_elements(&mut self, act: Act, family: u8, a: Attributes, audience: &mut dyn Audience) -> Result<(), Fault> {
        let (at, place, list) = self.elements(family, a)?;
        let set = self.next.set(place).ok_or(ENOENT)?;
        self.changes(at, place, set)?;
        let now = self.now;
        let (mut places, mut every) = (Vec::new(), list.is_none() && set.every(now).is_some());
        match list {
            None => {
                places.try_reserve_exact(set.len()).map_err(|_| ENOMEM)?;
                places.extend(0..set.len());
            }
            Some(list) => {
                for attribute in list.nested().each() {
                    let attribute = attribute?;
                    let [_, key, _, flags, ..] = attribute.nested().table::<12>(known(&[1, 2, 3, 4, 5, 6, 8]))?;
                    let flags = flags.map_or(Ok(0), |flags| flags.u32())?;
                    if flags & !(set::END | set::EVERY) != 0 {
                        return Err(attribute.fault(EOPNOTSUPP));
                    }
                    let found = if flags & set::EVERY != 0 {
                        every |= set.every(now).is_some();
                        set.every(now).map(|_| None).ok_or(ENOENT)
                    } else {
                        let key = Self::key(set, key.ok_or(attribute.fault(EINVAL))?).map_err(|fault| attribute.fault(fault.errno))?;
                        set.place(&key[..set.key_len], flags & set::END != 0).map(Some)
                    };
                    match found {
                        Ok(Some(place)) => push(&mut places, place)?,
                        Ok(None) => {}
                        Err(_) if act == Act::Destroy => {}
                        Err(errno) => return Err(attribute.fault(errno)),
                    }
                }
            }
        }
        if let Some(set) = self.next.set(place) {
            let table = &self.next.tables[at];
            for (key, element) in places.iter().filter_map(|&at| set.element(at, now)) {
                audience.told(true, &Change::Element(table, set, key, element), &self.next);
            }
            if let Some(element) = set.every(now).filter(|_| every) {
                audience.told(true, &Change::Element(table, set, &[], element), &self.next);
            }
        }
        let set = self.set_mut(place)?;
        set.remove(places, every);
        if set.is(set::INTERVAL) {
            push(&mut self.touched, (place, self.message))?;
        }
        Ok(())
    }
}

/// The type of a map's data when that is a verdict (NFT_DATA_VERDICT).
const VERDICT_TYPE: u32 = 0xffff_ff00;
