//! The entry of a file or directory (Microsoft FAT Specification, section 6),
//! and its times (6.3), which count local time from 1980 to 2107.

use super::table::Volume;
use crate::fs::errno::Errno;
use crate::fs::vfs::{NodeTimes, Timestamp};

pub const READ_ONLY: u8 = 1;
pub const LABEL: u8 = 8;
pub const DIRECTORY: u8 = 0x10;
pub const ARCHIVE: u8 = 0x20;
/// The attributes that mark a part of a long name, and those that tell.
pub const LONG: u8 = 0x0f;
pub const LONG_MASK: u8 = 0x3f;

const DAY: i64 = 86_400;
/// January 1, 1980, and the last two seconds of 2107, in Unix time.
const FIRST: i64 = 315_532_800;
const LAST: i64 = 4_354_819_198;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry(pub [u8; 32]);

impl Entry {
    fn word(&self, at: usize) -> u16 {
        u16::from_le_bytes([self.0[at], self.0[at + 1]])
    }

    fn set_word(&mut self, at: usize, value: u16) {
        self.0[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }

    pub fn attributes(&self) -> u8 {
        self.0[11]
    }

    pub fn is_directory(&self) -> bool {
        self.0[11] & DIRECTORY != 0
    }

    pub fn is_program(&self) -> bool {
        matches!(&self.0[8..11], b"EXE" | b"COM" | b"BAT")
    }

    /// The first cluster; the high half is not one on FAT12 and FAT16.
    pub fn cluster(&self, volume: &Volume) -> u32 {
        let high = if volume.shape.root_cluster != 0 { self.word(20) as u32 } else { 0 };
        (high << 16 | self.word(26) as u32) & 0x0fff_ffff
    }

    pub fn set_cluster(&mut self, cluster: u32) {
        self.set_word(20, (cluster >> 16) as u16);
        self.set_word(26, cluster as u16);
    }

    pub fn size(&self) -> u32 {
        super::shape::long(&self.0, 28)
    }

    pub fn set_size(&mut self, size: u32) {
        self.0[28..].copy_from_slice(&size.to_le_bytes());
    }

    /// `offset` is how many seconds local time is ahead.
    pub fn times(&self, offset: i64) -> NodeTimes {
        let mtime = seconds(self.word(24), self.word(22)).unwrap_or(FIRST) - offset;
        let mtime = Timestamp { sec: mtime, nsec: 0 };
        let atime = seconds(self.word(18), 0).map_or(mtime, |time| Timestamp { sec: time - offset, nsec: 0 });
        let btime = seconds(self.word(16), self.word(14)).map(|time| {
            let hundredths = self.0[13].min(199);
            Timestamp { sec: time - offset + (hundredths / 100) as i64, nsec: hundredths as u32 % 100 * 10_000_000 }
        });
        NodeTimes { atime, mtime, ctime: mtime, btime }
    }

    pub fn set_written(&mut self, time: Timestamp, offset: i64) {
        let (date, time, _) = stamp(time, offset);
        self.set_word(24, date);
        self.set_word(22, time);
    }

    /// Only the day is kept.
    pub fn set_read(&mut self, time: Timestamp, offset: i64) {
        self.set_word(18, stamp(time, offset).0);
    }

    pub fn read_on(&self, time: Timestamp, offset: i64) -> bool {
        self.word(18) == stamp(time, offset).0
    }

    pub fn set_made(&mut self, now: Timestamp, offset: i64) {
        let (date, time, hundredths) = stamp(now, offset);
        self.set_word(16, date);
        self.set_word(14, time);
        self.0[13] = hundredths;
        self.set_written(now, offset);
        self.set_read(now, offset);
    }
}

fn seconds(date: u16, time: u16) -> Option<i64> {
    let (day, month, year) = (date as i64 & 31, date as i64 >> 5 & 15, date as i64 >> 9);
    if day == 0 || !(1..=12).contains(&month) {
        return None;
    }
    // Days from March 1 of the year that starts there, as a leap day then
    // comes last.
    let (year, month) = if month > 2 { (1980 + year, month - 3) } else { (1979 + year, month + 9) };
    let days = year * 365 + year / 4 - year / 100 + year / 400 + (month * 153 + 2) / 5 + day - 1;
    let (hour, minute, second) = (time as i64 >> 11, time as i64 >> 5 & 63, (time as i64 & 31) * 2);
    Some((days - 719_468) * DAY + hour.min(23) * 3600 + minute.min(59) * 60 + second.min(58))
}

/// The date, the time, and the hundredths of a second that these leave out.
fn stamp(time: Timestamp, offset: i64) -> (u16, u16, u8) {
    let local = time.sec.saturating_add(offset);
    let hundredths = if (FIRST..=LAST).contains(&local) { local % 2 * 100 + time.nsec as i64 / 10_000_000 } else { 0 };
    let local = local.clamp(FIRST, LAST);
    let (days, rest) = (local / DAY + 719_468, local % DAY);
    // The other way round; the years of this range have no century without a
    // leap day but 2100.
    let century = (days * 4 + 3) / 146_097;
    let in_century = days - century * 146_097 / 4;
    let year = (in_century * 4 + 3) / 1461;
    let in_year = in_century - year * 1461 / 4;
    let month = (in_year * 5 + 2) / 153;
    let day = in_year - (month * 153 + 2) / 5 + 1;
    let (year, month) = (century * 100 + year + (month >= 10) as i64, if month < 10 { month + 3 } else { month - 9 });
    let date = (year - 1980) << 9 | month << 5 | day;
    let clock = rest / 3600 << 11 | rest / 60 % 60 << 5 | rest % 60 / 2;
    (date as u16, clock as u16, hundredths as u8)
}

impl Volume {
    pub fn entry(&mut self, at: u64) -> Result<Entry, Errno> {
        self.pages.get(&self.disk, &self.shape, at).map(Entry)
    }

    pub fn set_entry(&mut self, at: u64, entry: &Entry) -> Result<(), Errno> {
        self.pages.put(&self.disk, &self.shape, at, &entry.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_day_and_the_ends_of_the_range_come_back() {
        for day in 0..46_751 {
            let time = Timestamp { sec: FIRST + day * DAY + day % 43_200 * 2, nsec: 0 };
            let (date, clock, hundredths) = stamp(time, 0);
            assert_eq!((seconds(date, clock), hundredths), (Some(time.sec), 0));
        }
        assert_eq!(seconds(0x21, 0), Some(FIRST));
        assert_eq!(seconds(0xff9f, 0xbf7d), Some(LAST));
        assert_eq!(stamp(Timestamp { sec: 0, nsec: 0 }, 0), (0x21, 0, 0));
        assert_eq!(stamp(Timestamp { sec: LAST + 5, nsec: 0 }, 0), (0xff9f, 0xbf7d, 0));
        // `date -u -d @1614834367` is Thu Mar  4 05:06:07 UTC 2021.
        assert_eq!(stamp(Timestamp { sec: 1_614_834_367, nsec: 890_000_000 }, 0), (0x5264, 0x28c3, 189));
        assert_eq!(seconds(0, 0), None);
    }
}
