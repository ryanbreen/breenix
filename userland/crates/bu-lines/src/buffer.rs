//! POSIX ed numbers lines from 1 and uses address 0 for insertion at the start.
//! Marks and global selections follow line identities as offsets change.
use super::{Result, ADDRESS};
use std::{collections::BTreeMap, rc::Rc};

pub(crate) type Text = Rc<[u8]>;
#[derive(Clone)]
pub(crate) struct Line {
    pub id: u64,
    pub text: Text,
}

#[derive(Default)]
struct Change {
    dot: usize,
    edits: Vec<Edit>,
    version: u64,
    partial: bool,
}
struct Edit {
    at: usize,
    remove: usize,
    insert: Vec<Line>,
}

#[derive(Default)]
pub struct Buffer {
    pub(crate) lines: Vec<Line>,
    pub(crate) dot: usize,
    pub(crate) registers: BTreeMap<u8, Vec<Text>>,
    characterwise: std::collections::BTreeSet<u8>,
    columns: BTreeMap<u8, usize>,
    pub(crate) marks: BTreeMap<u8, u64>,
    clock: u64,
    version: u64,
    saved: u64,
    partial: bool,
    pending: Change,
    undo: Vec<Change>,
    redo: Vec<Change>,
}

impl Buffer {
    pub fn current(&self) -> usize {
        self.dot
    }
    pub fn len(&self) -> usize {
        self.lines.len()
    }
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
    pub fn revision(&self) -> u64 {
        self.version
    }
    pub fn modified(&self) -> bool {
        self.version != self.saved
    }
    pub fn line(&self, n: usize) -> Option<&[u8]> {
        self.lines.get(n.checked_sub(1)?).map(|l| l.text.as_ref())
    }
    pub fn line_id(&self, n: usize) -> Option<u64> {
        self.lines.get(n.checked_sub(1)?).map(|l| l.id)
    }
    pub fn bytes(&self) -> Vec<u8> {
        self.range(1, self.len())
    }
    pub(crate) fn mark_recovered(&mut self) {
        self.clock += 1;
        self.version = self.clock;
    }
    pub(crate) fn saved(&mut self) {
        self.saved = self.version
    }
    pub(crate) fn range(&self, lo: usize, hi: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        for n in lo..=hi {
            bytes.extend_from_slice(&self.lines[n - 1].text);
            if n != self.len() || !self.partial {
                bytes.push(b'\n')
            }
        }
        bytes
    }
    pub(crate) fn load(&mut self, data: &[u8], partial: bool) {
        *self = Self {
            clock: self.clock,
            registers: std::mem::take(&mut self.registers),
            characterwise: std::mem::take(&mut self.characterwise),
            ..Self::default()
        };
        self.lines = self.fresh(split(data));
        self.dot = self.len();
        self.partial = partial;
    }
    pub(crate) fn fresh(&mut self, lines: Vec<Text>) -> Vec<Line> {
        lines
            .into_iter()
            .map(|text| {
                self.clock += 1;
                Line {
                    id: self.clock,
                    text,
                }
            })
            .collect()
    }
    pub(crate) fn position(&self, id: u64) -> Option<usize> {
        self.lines.iter().position(|l| l.id == id).map(|i| i + 1)
    }
    pub(crate) fn check(&self, lo: usize, hi: usize) -> Result<()> {
        if lo == 0 || lo > hi || hi > self.len() {
            Err(ADDRESS)
        } else {
            Ok(())
        }
    }
    pub(crate) fn yank(&mut self, lo: usize, hi: usize, reg: u8, deleted: bool) {
        let text: Vec<_> = self.lines[lo - 1..hi]
            .iter()
            .map(|l| l.text.clone())
            .collect();
        self.store(reg, text, false, deleted);
    }
    pub(crate) fn replace(&mut self, at: usize, remove: usize, lines: Vec<Text>) {
        let mut insert = self.fresh(lines);
        // Marks and vi U both follow the first line across in-place edits.
        if remove != 0 && !insert.is_empty() {
            insert[0].id = self.lines[at].id;
        }
        self.splice(at, remove, insert)
    }
    // Record only displaced lines. Replaying the inverse in reverse order
    // builds redo without retaining a buffer snapshot for each keystroke.
    pub(crate) fn splice(&mut self, at: usize, remove: usize, insert: Vec<Line>) {
        if remove == 0 && insert.is_empty() {
            return;
        }
        if self.pending.edits.is_empty() {
            self.pending.dot = self.dot;
            self.pending.version = self.version;
            self.pending.partial = self.partial;
            self.clock += 1;
            self.version = self.clock;
            self.redo.clear();
        }
        if at + remove == self.len() && (remove == 0 || insert.is_empty()) {
            self.partial = false
        }
        let count = insert.len();
        let old = self.lines.splice(at..at + remove, insert).collect();
        self.pending.edits.push(Edit {
            at,
            remove: count,
            insert: old,
        });
        self.dot = if count == 0 {
            (at + 1).min(self.len())
        } else {
            at + count
        };
    }
    /// Screen edits use zero-based splice offsets just like Vec::splice.
    /// Consecutive replacements of the line being typed need only its
    /// original version for undo, even for a long insertion.
    pub fn edit(&mut self, at: usize, remove: usize, lines: Vec<Rc<[u8]>>) -> Result<()> {
        if at > self.len() || remove > self.len() - at {
            return Err(ADDRESS);
        }
        if remove == 1
            && lines.len() == 1
            && self
                .pending
                .edits
                .last()
                .is_some_and(|e| e.at == at && e.remove == 1)
        {
            self.lines[at].text = lines[0].clone();
            self.dot = at + 1;
        } else {
            self.replace(at, remove, lines);
        }
        Ok(())
    }
    pub fn focus(&mut self, line: usize) {
        self.dot = line.max(1).min(self.len());
    }
    pub fn mark(&mut self, key: u8, row: usize, col: usize) -> Result<()> {
        self.check(row, row)?;
        self.marks.insert(key, self.lines[row - 1].id);
        self.columns.insert(key, col);
        Ok(())
    }
    pub fn marked(&self, key: u8) -> Result<(usize, usize)> {
        let id = self.marks.get(&key).ok_or("Unset mark")?;
        Ok((
            self.position(*id).ok_or("Deleted mark")?,
            self.columns.get(&key).copied().unwrap_or(0),
        ))
    }
    // POSIX ex and vi, Buffers. Uppercase appends to the corresponding
    // lowercase register. Only characterwise pieces share a boundary line.
    pub fn store(&mut self, reg: u8, mut data: Vec<Text>, mut chars: bool, deleted: bool) {
        if deleted {
            for key in (b'2'..=b'9').rev() {
                if let Some(old) = self.registers.remove(&(key - 1)) {
                    let shape = self.characterwise.remove(&(key - 1));
                    self.assign(key, old, shape);
                }
            }
            self.assign(b'1', data.clone(), chars);
        }
        self.assign(b'"', data.clone(), chars);
        if reg.is_ascii_alphabetic() {
            let name = reg.to_ascii_lowercase();
            if reg.is_ascii_uppercase() {
                if let Some(mut old) = self.registers.remove(&name) {
                    chars &= self.characterwise.contains(&name);
                    if chars && !old.is_empty() && !data.is_empty() {
                        let end = old.pop().unwrap();
                        old.push([end.as_ref(), data.remove(0).as_ref()].concat().into());
                    }
                    old.extend(data);
                    data = old;
                }
            }
            self.assign(name, data, chars);
        }
    }
    fn assign(&mut self, key: u8, data: Vec<Text>, chars: bool) {
        self.registers.insert(key, data);
        if chars {
            self.characterwise.insert(key);
        } else {
            self.characterwise.remove(&key);
        }
    }
    pub fn register(&self, reg: u8) -> Option<(&[Text], bool)> {
        let key = reg.to_ascii_lowercase();
        Some((self.registers.get(&key)?, self.characterwise.contains(&key)))
    }
    pub fn finish(&mut self) -> bool {
        if self.pending.edits.is_empty() {
            return false;
        }
        self.undo.push(std::mem::take(&mut self.pending));
        true
    }
    fn reverse(&mut self, mut change: Change) -> Change {
        std::mem::swap(&mut self.dot, &mut change.dot);
        std::mem::swap(&mut self.version, &mut change.version);
        std::mem::swap(&mut self.partial, &mut change.partial);
        change.edits.reverse();
        for e in &mut change.edits {
            let count = e.insert.len();
            e.insert = self
                .lines
                .splice(e.at..e.at + e.remove, std::mem::take(&mut e.insert))
                .collect();
            e.remove = count;
        }
        change
    }
    pub fn undo(&mut self) -> Result<()> {
        self.finish();
        let change = self.undo.pop().ok_or("Nothing to undo")?;
        let inverse = self.reverse(change);
        self.redo.push(inverse);
        Ok(())
    }
    pub fn redo(&mut self) -> Result<()> {
        let change = self.redo.pop().ok_or("Nothing to redo")?;
        let inverse = self.reverse(change);
        self.undo.push(inverse);
        Ok(())
    }
}
pub(crate) fn split(data: &[u8]) -> Vec<Text> {
    if data.is_empty() {
        return vec![];
    }
    data.strip_suffix(b"\n")
        .unwrap_or(data)
        .split(|&b| b == b'\n')
        .map(Text::from)
        .collect()
}
