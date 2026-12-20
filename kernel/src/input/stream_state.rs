const LEDGER_EVENTS: usize = 8192;
const MAX_BATCH: usize = input_abi::READER_EVENTS - 1;

struct Record {
    event: Event,
    payload: Vec<u8>,
}
struct Batch {
    records: Vec<Event>,
    bytes: Vec<u8>,
}
struct Reader {
    batches: VecDeque<Arc<Batch>>,
    events: usize,
    dropped: Option<Event>,
    wake: Arc<WaitQueueHead>,
    /// Opened by a non-root caller through the seat (`fs::devfs::seat`).
    seat: bool,
    /// The seat changed hands since: the reader is at end of file and gets no further events.
    revoked: bool,
}
struct Device {
    capabilities: Vec<Capability>,
    injector_time: bool,
    last_time: u64,
    modifiers: u8,
    reserved: u16,
    held: Vec<Event>,
}
struct Held {
    event: Event,
    window: u64,
}
struct Grab {
    reader: u64,
    devices: Vec<u32>,
    holder: u64,
    epoch: u64,
}
fn fold_modifiers(devices: impl Iterator<Item = (u32, u8)>, selection: Option<&[u32]>) -> u8 {
    devices
        .filter(|(id, _)| selection.is_none_or(|ids| ids.is_empty() || ids.contains(id)))
        .fold(0, |all, (_, modifiers)| all | modifiers)
}
fn publication_flags(modifiers: u8, origin: u32) -> u32 {
    u32::from(modifiers & input_abi::modifier::MASK as u8) | (origin & input_abi::SYNTHETIC)
}
struct Row {
    event: Event,
    reader: Option<u64>,
    outcome: Option<Disposition>,
}
struct Release {
    window: u64,
    source: Event,
}
struct ConsoleKey {
    code: u16,
    value: i32,
    modifiers: super::event::Modifiers,
    reserved: bool,
}
struct InputIndex<K, V>(Vec<(K, V)>);

impl<K: Ord + Copy, V> InputIndex<K, V> {
    const fn new() -> Self { Self(Vec::new()) }

    fn position(&self, key: &K) -> Result<usize, usize> {
        self.0.binary_search_by_key(key, |row| row.0)
    }

    fn get(&self, key: &K) -> Option<&V> {
        self.position(key).ok().map(|at| &self.0[at].1)
    }

    fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        self.position(key).ok().map(|at| &mut self.0[at].1)
    }

    fn insert_reserved(&mut self, key: K, value: V) {
        match self.position(&key) {
            Ok(at) => self.0[at].1 = value,
            Err(at) => {
                debug_assert!(self.0.len() < self.0.capacity());
                self.0.insert(at, (key, value));
            }
        }
    }

    fn remove(&mut self, key: &K) {
        if let Ok(at) = self.position(key) {
            self.0.remove(at);
        }
    }
}

struct State {
    next_reader: u64,
    next_device: u32,
    next_hardware: u32,
    next_serial: u64,
    readers: InputIndex<u64, Reader>,
    devices: InputIndex<u32, Device>,
    ledger: VecDeque<Row>,
    grab: Option<Grab>,
    releases: VecDeque<Release>,
    recipients: Vec<((u32, u64), Held)>,
    removals: VecDeque<u32>,
    next_derived: u64,
    derivations: InputIndex<(u64, u32), Disposition>,
}
impl State {
    const fn new() -> Self {
        Self {
            next_reader: 1,
            next_device: 1024,
            next_hardware: 1,
            next_serial: 1,
            readers: InputIndex::new(),
            devices: InputIndex::new(),
            ledger: VecDeque::new(),
            grab: None,
            releases: VecDeque::new(),
            recipients: Vec::new(),
            removals: VecDeque::new(),
            next_derived: 1 << 63,
            derivations: InputIndex::new(),
        }
    }
    fn finish(&mut self, serial: u64, outcome: u32, why: u32) {
        if let Some(row) = row_mut(&mut self.ledger, serial) {
            if row.outcome.is_none() {
                row.outcome = Some(Disposition {
                    serial,
                    disposition: outcome,
                    reason: why,
                    ..Disposition::default()
                });
            }
        }
    }
    fn save_derivation(&mut self, key: (u64, u32), outcome: Disposition) {
        self.derivations.insert_reserved(key, outcome);
        if self.derivations.0.len() > input_abi::READER_EVENTS {
            self.derivations.0.remove(0);
        }
    }

    fn recipient_admission(&mut self, recipients: usize) -> Result<(), u64> {
        self.recipients.try_reserve(1).map_err(|_| ENOMEM as u64)?;
        self.releases.try_reserve(recipients).map_err(|_| ENOMEM as u64)
    }

    fn release_grab(&mut self, reader: u64, outcome: u32, why: u32) {
        if self.grab.as_ref().is_none_or(|g| g.reader != reader) {
            return;
        }
        let selection = self.grab.take().unwrap().devices;
        for row in self
            .ledger
            .iter_mut()
            .filter(|row| row.reader == Some(reader))
        {
            if row.outcome.is_none() {
                row.outcome = Some(Disposition {
                    serial: row.event.serial,
                    disposition: outcome,
                    reason: why,
                    ..Disposition::default()
                });
            }
        }
        // Retain recipient routing before clearing held state. A task-context
        // service delivers derived releases outside descriptor teardown.
        for (_, held) in self.recipients.extract_if(.., |((id, _), _)| selection.is_empty() || selection.contains(id)) {
            self.releases.push_back(Release {
                window: held.window,
                source: held.event,
            });
        }
        for (id, d) in &mut self.devices.0 {
            if selection.is_empty() || selection.contains(id) {
                d.modifiers = 0;
                d.reserved = 0;
                d.held.clear();
            }
        }
    }
    fn removal_count(&self, id: u32) -> usize {
        self.devices.get(&id).map_or(0, |d| d.held.len() + 1)
    }
    fn removal_ready(&self) -> bool {
        self.removals.front().is_some_and(|id| {
            self.ledger.len() + self.removal_count(*id)
                <= LEDGER_EVENTS
                    + self
                        .ledger
                        .iter()
                        .take_while(|row| row.outcome.is_some())
                        .count()
        })
    }
    fn remove_device(&mut self, id: u32) -> Result<Vec<ConsoleKey>, u64> {
        let d = self.devices.get(&id).unwrap();
        let time_ns = if d.injector_time {
            d.last_time
        } else {
            crate::window::events::now_ns()
        };
        let mut records = Vec::new();
        records.try_reserve_exact(d.held.len() + 1).map_err(|_| ENOMEM as u64)?;
        records.extend(d.held.iter().map(|press| Record {
                event: Event {
                    kind: kind::KEY,
                    code: press.code,
                    value: 0,
                    time_ns,
                    ..Event::default()
                },
                payload: Vec::new(),
            }));
        records.push(Record {
            event: Event {
                kind: kind::SYN,
                code: syn::REPORT,
                time_ns,
                ..Event::default()
            },
            payload: Vec::new(),
        });
        let console = self.publish(id, records)?;
        self.devices.remove(&id);
        Ok(console)
    }

    fn reserve_ledger(&mut self, count: usize) -> Result<(), u64> {
        if self
            .next_serial
            .checked_add(count as u64)
            .is_none_or(|end| end >= 1 << 63)
        {
            return Err(ENOSPC as u64);
        }
        while self.ledger.len() + count > LEDGER_EVENTS {
            let Some(row) = self.ledger.front() else {
                break;
            };
            if row.outcome.is_none() {
                let event = row.event;
                let reader = row.reader;
                // Custody cannot pin the bounded history indefinitely. Report
                // the loss before retiring this row, just as reader overflow does.
                self.finish(event.serial, disposition::LOST, reason::OVERFLOW);
                if let Some(reader) = reader.and_then(|id| self.readers.get_mut(&id)) {
                    reader.dropped = Some(Event {
                        kind: kind::SYN,
                        code: syn::DROPPED,
                        ..event
                    });
                }
            }
            self.ledger.pop_front();
        }
        Ok(())
    }
    fn publish(&mut self, device: u32, records: Vec<Record>) -> Result<Vec<ConsoleKey>, u64> {
        let mut console = Vec::new();
        let key_count = records.iter().filter(|r| r.event.kind == kind::KEY).count();
        console.try_reserve_exact(key_count).map_err(|_| ENOMEM as u64)?;
        let holder = self.grab.as_ref().map(|g| g.reader);
        let selected = self
            .grab
            .as_ref()
            .is_none_or(|g| g.devices.is_empty() || g.devices.contains(&device));
        let bytes = records.iter().map(|r| 32 + r.payload.len()).sum();
        let mut all = reserve_batch(records.len(), bytes)?;
        let mut grabbed = if holder.is_some() { Some(reserve_batch(records.len(), bytes)?) } else { None };
        let mut lost = Vec::new();
        if holder.is_some() {
            lost.try_reserve_exact(input_abi::READER_EVENTS + records.len()).map_err(|_| ENOMEM as u64)?;
        }
        self.devices.get_mut(&device).ok_or(ENODEV as u64)?.held
            .try_reserve(key_count).map_err(|_| ENOMEM as u64)?;
        let slots = records.len().min(LEDGER_EVENTS - self.ledger.len());
        self.ledger.try_reserve(slots).map_err(|_| ENOMEM as u64)?;
        self.reserve_ledger(records.len())?;
        let all_batch = Arc::get_mut(&mut all).unwrap();
        let mut grabbed_batch = grabbed.as_mut().map(|b| Arc::get_mut(b).unwrap());
        for mut record in records {
            let e = &mut record.event;
            e.device = device;
            e.serial = self.next_serial;
            self.next_serial += 1;
            let d = self.devices.get_mut(&device).expect("live input device");
            if e.kind == kind::SYN && e.code == syn::DROPPED {
                d.held.clear();
                d.modifiers = 0;
                d.reserved = 0;
            }
            if e.kind == kind::KEY {
                d.modifiers = super::event::update_modifiers(d.modifiers, e.code, e.value);
                match (e.value, d.held.binary_search_by_key(&e.code, |held| held.code)) {
                    (1, Ok(at)) => d.held[at] = *e,
                    (1, Err(at)) => d.held.insert(at, *e),
                    (0, Ok(at)) => { d.held.remove(at); }
                    _ => {}
                }
            }
            let mods = super::event::Modifiers(fold_modifiers(
                self.devices.0.iter().map(|&(id, ref d)| (id, d.modifiers)),
                self.grab.as_ref().map(|g| g.devices.as_slice()),
            ));
            let flags = mods.shift() as u8
                | (mods.ctrl() as u8) << 1
                | (mods.alt() as u8) << 2
                | (mods.meta() as u8) << 3;
            let trace_flags = publication_flags(flags, e.flags);
            e.flags = u32::from(flags);
            let d = self.devices.get_mut(&device).unwrap();
            let console_reserved = e.kind == kind::KEY
                && super::event::reserved(&mut d.reserved, e.code, e.value, mods);
            if e.kind == kind::KEY && (holder.is_none() || console_reserved) && selected {
                console.push(ConsoleKey {
                    code: e.code,
                    value: e.value,
                    modifiers: mods,
                    reserved: console_reserved,
                });
            }
            let outcome = if e.kind == kind::SYN && e.code == syn::DROPPED {
                Some(Disposition {
                    serial: e.serial,
                    disposition: disposition::LOST,
                    reason: reason::OVERFLOW,
                    ..Disposition::default()
                })
            } else if !selected {
                Some(Disposition {
                    serial: e.serial,
                    disposition: disposition::REJECTED,
                    reason: reason::NOT_SELECTED,
                    ..Disposition::default()
                })
            } else if holder.is_none() || console_reserved
            {
                Some(Disposition {
                    serial: e.serial,
                    disposition: disposition::WM_HANDLED,
                    ..Disposition::default()
                })
            } else {
                None
            };
            crate::window::pipeline::record(1, device as u64, e.time_ns, e.serial);
            crate::window::pipeline::record(16, device as u64, u64::from(trace_flags), e.serial);
            self.ledger.push_back(Row {
                event: *e,
                reader: holder,
                outcome,
            });
            all_batch.push(&record);
            if let Some(batch) = grabbed_batch.as_deref_mut().filter(|_| !console_reserved) {
                batch.push(&record);
            }
        }
        for (id, reader) in &mut self.readers.0 {
            let id = *id;
            if reader.revoked || (holder == Some(id) && !selected) {
                continue;
            }
            let b = if holder == Some(id) {
                grabbed.as_ref().unwrap()
            } else {
                &all
            };
            if b.records.is_empty() {
                continue;
            }
            while reader.events + b.records.len() + usize::from(reader.dropped.is_some())
                > input_abi::READER_EVENTS
            {
                let Some(old) = reader.batches.pop_front() else {
                    break;
                };
                reader.events -= old.records.len();
                for r in &old.records {
                    if holder == Some(id) {
                        lost.push(r.serial);
                    }
                }
                reader.dropped = Some(Event {
                    kind: kind::SYN,
                    code: syn::DROPPED,
                    device,
                    serial: old.records.last().unwrap().serial,
                    time_ns: old.records.last().unwrap().time_ns,
                    ..Event::default()
                });
            }
            if reader.events + b.records.len() + usize::from(reader.dropped.is_some())
                > input_abi::READER_EVENTS
            {
                // A concurrent read owns the remaining records; retain its lease
                // and report this whole new batch as lost instead of exceeding bounds.
                if holder == Some(id) {
                    lost.extend(b.records.iter().map(|r| r.serial));
                }
                let e = *b.records.last().unwrap();
                reader.dropped = Some(Event {
                    kind: kind::SYN,
                    code: syn::DROPPED,
                    ..e
                });
                continue;
            }
            reader.events += b.records.len();
            reader.batches.push_back(b.clone());
        }
        for serial in lost {
            self.finish(serial, disposition::LOST, reason::OVERFLOW);
        }
        Ok(console)
    }
}
fn row_mut(ledger: &mut VecDeque<Row>, serial: u64) -> Option<&mut Row> {
    let first = ledger.front()?.event.serial;
    #[cfg(test)]
    ROW_LOOKUPS.fetch_add(1, Ordering::Relaxed);
    ledger.get_mut(usize::try_from(serial.checked_sub(first)?).ok()?)
}
#[cfg(test)]
static ROW_LOOKUPS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
