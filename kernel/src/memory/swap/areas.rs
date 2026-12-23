//! The swap areas that are on, and which one the next page goes to. Compiled
//! unchanged by `tools/swap-host-tests`; `D` is the kernel's device.

use super::slots::Slots;

/// swapon(2), "NOTES": the kernel allows 32 areas at most.
pub const MOST_AREAS: usize = 32;

/// Where a swapped page is: slot `slot` of area `area`. Slot 0 is the area's
/// header, so an entry's word is not 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    area: u8,
    slot: u32,
}

impl Entry {
    pub fn word(self) -> u64 {
        u64::from(self.area) << 32 | u64::from(self.slot)
    }

    pub fn from_word(word: u64) -> Option<Self> {
        (word != 0).then_some(Self { area: (word >> 32) as u8, slot: word as u32 })
    }

    pub fn area(self) -> usize {
        usize::from(self.area)
    }

    /// The page of the device that holds the slot.
    pub fn page(self) -> u64 {
        u64::from(self.slot)
    }
}

pub struct Area<D> {
    pub device: D,
    pub priority: i32,
    slots: Slots,
    /// swapoff(2) is emptying it.
    draining: bool,
    /// A write failed.
    failed: bool,
    /// When a page last went to it, to take areas of one priority in turn.
    turn: u64,
}

/// One area as `/proc/swaps` lists it, in pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usage {
    pub total: u32,
    pub used: u32,
    pub priority: i32,
}

pub struct Areas<D> {
    list: [Option<Area<D>>; MOST_AREAS],
    turn: u64,
    /// The areas, a bit for each, whose device had no memory for a page that
    /// `swapd` has still to write. They get no other page until it has.
    short: u32,
}
const _: () = assert!(MOST_AREAS <= u32::BITS as usize);

impl<D> Areas<D> {
    pub const fn new() -> Self {
        Self { list: [const { None }; MOST_AREAS], turn: 0, short: 0 }
    }

    /// Turn an area on. Without a `priority` it gets one lower than each area
    /// has now, and below 0 (swapon(2), "Priority"; the reference system gives
    /// the first -1). The device and slots come back when there are 32.
    pub fn add(&mut self, device: D, slots: Slots, priority: Option<i32>) -> Result<usize, (D, Slots)> {
        let Some(index) = self.list.iter().position(Option::is_none) else {
            return Err((device, slots));
        };
        let priority = priority.unwrap_or_else(|| {
            self.list.iter().flatten().map(|area| area.priority).min().unwrap_or(0).min(0) - 1
        });
        self.list[index] = Some(Area { device, priority, slots, draining: false, failed: false, turn: 0 });
        Ok(index)
    }

    pub fn get(&self, index: usize) -> Option<&Area<D>> {
        self.list.get(index)?.as_ref()
    }

    fn slots(&mut self, entry: Entry) -> &mut Slots {
        &mut self.list[entry.area()].as_mut().expect("a swap entry's area is on").slots
    }

    /// The areas that are on, in the order of their places.
    pub fn iter(&self) -> impl Iterator<Item = (usize, &Area<D>)> {
        self.list.iter().enumerate().filter_map(|(index, area)| Some((index, area.as_ref()?)))
    }

    /// A slot for the page in `frame`, in the open area of the highest priority
    /// that has one. Areas of the same priority take turns (swapon(2)).
    pub fn take(&mut self, frame: u64) -> Option<Entry> {
        let area = (0..MOST_AREAS)
            .filter(|&index| self.short >> index & 1 == 0)
            .filter(|&index| {
                self.list[index].as_ref().is_some_and(|area| !area.closed() && area.slots.used() < area.slots.total())
            })
            .max_by_key(|&index| {
                let area = self.list[index].as_ref().expect("filtered");
                (area.priority, core::cmp::Reverse(area.turn))
            })?;
        self.turn += 1;
        let chosen = self.list[area].as_mut().expect("filtered");
        let slot = chosen.slots.take(frame)?;
        chosen.turn = self.turn;
        Some(Entry { area: area as u8, slot })
    }

    #[must_use]
    pub fn hold(&mut self, entry: Entry) -> bool {
        self.slots(entry).hold(entry.slot)
    }

    pub fn frame(&mut self, entry: Entry) -> Option<u64> {
        self.slots(entry).frame(entry.slot)
    }

    pub fn written(&mut self, entry: Entry) -> u64 {
        self.slots(entry).written(entry.slot)
    }

    pub fn refill(&mut self, entry: Entry, frame: u64) {
        self.slots(entry).refill(entry.slot, frame);
    }

    /// `Slots::unfill` of area `index`.
    pub fn unfill(&mut self, index: usize, from: &mut usize) -> (Option<u64>, bool) {
        self.list[index].as_mut().map_or((None, false), |area| area.slots.unfill(from))
    }

    pub fn set_short(&mut self, short: u32) {
        self.short = short;
    }

    pub fn references(&mut self, entry: Entry) -> u64 {
        self.slots(entry).references(entry.slot)
    }

    #[must_use = "the frame is the caller's to free"]
    pub fn release(&mut self, entry: Entry) -> Option<u64> {
        self.slots(entry).release(entry.slot)
    }

    /// swapoff(2) began to empty the area, or gave up.
    pub fn set_draining(&mut self, index: usize, draining: bool) {
        if let Some(area) = self.list[index].as_mut() {
            area.draining = draining;
        }
    }

    /// The area that is being emptied. There is one at a time.
    pub fn draining(&self) -> Option<usize> {
        self.iter().find(|(_, area)| area.draining).map(|(index, _)| index)
    }

    /// The device refused a write: the area takes no page until it is turned
    /// off and on again.
    pub fn set_failed(&mut self, index: usize) {
        if let Some(area) = self.list[index].as_mut() {
            area.failed = true;
        }
    }

    /// Turn an area off, once its slots are free.
    pub fn remove(&mut self, index: usize) -> Option<Area<D>> {
        self.list[index].take_if(|area| area.slots.used() == 0)
    }

    /// Pages that could still go out: the free slots of the open areas.
    pub fn room(&self) -> u64 {
        self.iter().filter(|(_, area)| !area.closed()).map(|(_, area)| u64::from(area.slots.total() - area.slots.used())).sum()
    }

    /// The areas' pages, those in use, and those of them in a frame too.
    pub fn totals(&self) -> [u64; 3] {
        self.iter().fold([0; 3], |[total, used, cached], (_, area)| {
            let slots = &area.slots;
            [total + u64::from(slots.total()), used + u64::from(slots.used()), cached + u64::from(slots.cached())]
        })
    }
}

impl<D> Area<D> {
    /// Whether no page may go to it.
    pub fn closed(&self) -> bool {
        self.draining || self.failed
    }

    pub fn usage(&self) -> Usage {
        Usage { total: self.slots.total(), used: self.slots.used(), priority: self.priority }
    }
}
