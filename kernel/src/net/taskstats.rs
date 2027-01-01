//! The messages of generic netlink's family `TASKSTATS`, which tells what a thread or a process
//! used and how long it waited: the kernel's documentation of accounting (`taskstats`,
//! `taskstats-struct`, and `delay-accounting` on docs.kernel.org), and the numbers and the layout
//! of `<linux/taskstats.h>`. `process::taskstats` has the figures.

use super::ethtool::{message, GENERIC_HEADER};
use super::netlink::{Answer, Attributes, Refusal, Request};
use crate::syscall::errno::{EINVAL, EOPNOTSUPP, ERANGE};

pub const FAMILY: u16 = 18;
pub const NAME: &[u8] = b"TASKSTATS";
pub const GET: u8 = 1;
const NEW: u8 = 2;

const OF_THREAD: u16 = 1;
const OF_PROCESS: u16 = 2;
const RECORD: u16 = 3;
/// A number and its record, in one attribute.
const THREAD: u16 = 4;
const PROCESS: u16 = 5;

/// Whom a request is about, by the number that it gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Whom {
    Thread(u32),
    Process(u32),
}

pub fn read(request: &Request) -> Result<Whom, Refusal> {
    let (fixed, attributes) = Attributes::after(request.body(), GENERIC_HEADER)?;
    if fixed[0] != GET {
        return Err(EOPNOTSUPP.into());
    }
    let number = |kind| match attributes.get(kind) {
        None => Ok(None),
        Some(data) => data.first_chunk::<4>().map(|four| Some(u32::from_ne_bytes(*four))).ok_or(ERANGE),
    };
    match (number(OF_THREAD)?, number(OF_PROCESS)?) {
        (Some(thread), _) => Ok(Whom::Thread(thread)),
        (None, Some(process)) => Ok(Whom::Process(process)),
        // The records of who ends are not sent by themselves, so nobody can register for them.
        (None, None) if attributes.iter().next().is_some() => Err(EOPNOTSUPP.into()),
        (None, None) => Err(EINVAL.into()),
    }
}

/// What is told of a thread, and of a process only its `times`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Record<'a> {
    pub times: Times,
    pub thread: Option<Thread<'a>>,
}

/// Times in nanoseconds.
#[derive(Clone, Copy, Debug, Default)]
pub struct Times {
    /// How often it waited, and how long: for a processor, for a disk, for a page from swap, and for
    /// memory to be freed.
    pub delays: [[u64; 2]; 4],
    pub user: u64,
    pub system: u64,
    /// Since it began.
    pub elapsed: u64,
    /// How often it gave its processor up, and how often it lost it.
    pub switches: [u64; 2],
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Thread<'a> {
    pub name: &'a [u8],
    /// As wait(2) tells it, if it ended.
    pub exit_code: i32,
    pub nice: i8,
    pub policy: u8,
    pub user: u32,
    pub group: u32,
    pub thread: u32,
    pub process: u32,
    pub parent: u32,
    /// Seconds of the Epoch.
    pub began: u64,
    pub process_elapsed: u64,
    /// Minor and major.
    pub faults: [u64; 2],
    /// In kB: the most that was resident, and the most that was mapped.
    pub peaks: [u64; 2],
    /// proc_pid_io(5): rchar, wchar, syscr, syscw, read_bytes, and write_bytes.
    pub io: [u64; 6],
}

/// Version 14 of `struct taskstats`.
const VERSION: u16 = 14;
pub const SIZE: usize = 432;

impl Record<'_> {
    /// What is not measured is 0: the delays from thrashing, compaction, copies on write, and
    /// interrupts, the sums of memory over time, and the program's file.
    pub fn bytes(&self) -> [u8; SIZE] {
        let mut bytes = [0; SIZE];
        let mut put = |place: usize, value: &[u8]| bytes[place..place + value.len()].copy_from_slice(value);
        put(0, &VERSION.to_ne_bytes());
        let Times { delays: [processor, disk, swap, freed], user, system, elapsed, switches } = self.times;
        let ran = user + system;
        let mut numbers = |place: usize, values: &[u64]| {
            for (at, value) in values.iter().enumerate() {
                put(place + 8 * at, &value.to_ne_bytes());
            }
        };
        numbers(16, &processor);
        numbers(32, &disk);
        numbers(48, &swap);
        numbers(64, &[ran, ran]);
        numbers(144, &[elapsed / 1000, user / 1000, system / 1000]);
        numbers(272, &switches);
        numbers(304, &[ran]);
        numbers(312, &freed);
        if let Some(thread) = &self.thread {
            numbers(168, &thread.faults);
            numbers(200, &thread.peaks);
            numbers(216, &thread.io);
            // No processor here runs at a part of its speed by the kernel's wish.
            numbers(288, &[user / 1000, system / 1000]);
            numbers(344, &[thread.began]);
            numbers(376, &[thread.process_elapsed / 1000]);
            put(4, &thread.exit_code.to_ne_bytes());
            put(9, &thread.nice.to_ne_bytes());
            put(80, &thread.name[..thread.name.len().min(31)]);
            put(112, &[thread.policy]);
            let Thread { user, group, thread, process, parent, began, .. } = *thread;
            for (at, value) in [user, group, thread, parent, began as u32].into_iter().enumerate() {
                put(120 + 4 * at, &value.to_ne_bytes());
            }
            put(368, &process.to_ne_bytes());
        }
        bytes
    }
}

pub fn tell(answer: &mut Answer, request: &Request, whom: Whom, record: &Record) {
    let (both, kind, number) = match whom {
        Whom::Thread(number) => (THREAD, OF_THREAD, number),
        Whom::Process(number) => (PROCESS, OF_PROCESS, number),
    };
    message(answer, request, FAMILY, NEW, |m| {
        m.nested(both, |m| {
            m.number(kind, number);
            m.attribute(RECORD, &record.bytes());
        });
    });
}
