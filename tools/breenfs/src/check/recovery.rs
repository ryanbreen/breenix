//! Recovery's choice of M (format sections 2.5 and 5, invariant S3).
//!
//! Each candidate generation, highest first, passes when its space root matches its pointer
//! and so does each FS tree root that a ROOT item written in that generation names. The
//! search follows SPACE paths that can hold a ROOT or the slot's exact journal REF.

use std::io;

use super::image::Image;
use super::node::{self, Expect, Node};
use super::raw::{u32_at, u64_at, BlockPtr, Key, TREE_FS, TREE_SPACE};
use super::report::Report;
use super::slots::{Slot, Slots};

pub const ROOT_OBJECT: u64 = 0xFFFF_FFFF_FFFF_FF10;
pub const ROOT_TYPE: u8 = 0x90;
const REF_TYPE: u8 = 0x80;
const JOURNAL_REF_KIND: u8 = 4;

/// Returns the slot holding M. When no candidate passes, reports S3 and returns no slot.
pub fn choose<'s>(image: &Image, slots: &'s Slots, report: &mut Report) -> io::Result<Option<&'s Slot>> {
    if slots.valid.is_empty() && slots.reserved_rejected {
        // Slot inspection already reported S1 for the recognized but unusable copies.
        return Ok(None);
    }
    let mut journal_rejected = slots.journal_rejected;
    let mut candidates: Vec<_> = slots.valid.iter().collect();
    candidates.sort_by_key(|slot| std::cmp::Reverse(slot.generation));
    let mut rejected: Vec<(&Slot, String)> = Vec::new();
    let mut chosen: Option<&Slot> = None;
    for slot in candidates {
        let generation = slot.generation;
        if let Some(selected) = chosen {
            if generation < selected.generation {
                break;
            }
            if slot.journal.is_none()
                || (selected.journal.is_some()
                    && slot.raw[296..336] == selected.raw[296..336]
                    && slot.raw[88..112] == selected.raw[88..112])
            {
                continue;
            }
        }
        match candidate_problem(image, slot)? {
            None if chosen.is_none() => chosen = Some(slot),
            None => (),
            Some(Problem::Tree(reason)) => rejected.push((slot, reason)),
            Some(Problem::Journal) => {
                journal_rejected = true;
                let reason = "missing or invalid journal REF";
                report.error("S3", format!("{}: skipped generation {generation} with {reason}", slot.name()));
                rejected.push((slot, reason.into()));
            }
        }
    }
    if let Some(slot) = chosen {
        for (rejected_slot, reason) in rejected {
            let generation = slot.generation;
            let status = if rejected_slot.generation > generation { "is abandoned above" } else { "was skipped at" };
            report.warning(format!(
                "{} generation {} {status} M = {generation}: {reason}",
                rejected_slot.name(),
                rejected_slot.generation,
            ));
        }
        if journal_rejected {
            report.warning(format!("M = {} is eligible for read-only recovery due to a rejected journal slot", slot.generation));
        }
        return Ok(Some(slot));
    }
    let reasons: Vec<_> = rejected.iter().map(|(slot, r)| format!("{} generation {}: {r}", slot.name(), slot.generation)).collect();
    report.error("S3", format!("no valid slot's roots match their pointers ({})", reasons.join("; ")));
    Ok(None)
}

enum Problem {
    Tree(String),
    Journal,
}

fn candidate_problem(image: &Image, slot: &Slot) -> io::Result<Option<Problem>> {
    let ptr = slot.space_root;
    let expect = Expect {
        addr: ptr.addr,
        tree: TREE_SPACE,
        generation: Some(ptr.generation),
        csum: Some(ptr.csum),
        level: Some((ptr.level, "N1")),
        uuid: &slot.uuid,
    };
    let mut roots = Vec::new();
    let mut journal = slot.journal.map(|(start, blocks)| {
        (Key { object: start, ty: REF_TYPE, offset: blocks }, false)
    });
    if let Err(reason) = find_candidate_items(image, slot, &expect, &mut roots, &mut journal)? {
        return Ok(Some(Problem::Tree(reason)));
    }
    for (id, root) in roots.iter().filter(|(_, r)| r.generation == slot.generation) {
        let expect = Expect {
            addr: root.addr,
            tree: TREE_FS,
            generation: Some(root.generation),
            csum: Some(root.csum),
            level: Some((root.level, "N1")),
            uuid: &slot.uuid,
        };
        if let Err(reason) = verify(image, slot, &expect)? {
            return Ok(Some(Problem::Tree(format!("root {id}: {reason}"))));
        }
    }
    Ok(journal.is_some_and(|(_, found)| !found).then_some(Problem::Journal))
}

/// Reads the node `expect` names, or the reason it fails its pointer.
fn verify(image: &Image, slot: &Slot, expect: &Expect<'_>) -> io::Result<Result<Node, String>> {
    if !node::in_node_area(expect.addr, slot.total_blocks) {
        return Ok(Err(format!("node {} outside the node area", expect.addr)));
    }
    let n = node::read(image, expect.addr)?;
    Ok(match node::compare(&n, expect).first() {
        Some(m) => Err(format!("node {}: {}", expect.addr, m.detail)),
        None => Ok(n),
    })
}

fn find_candidate_items(
    image: &Image,
    slot: &Slot,
    expect: &Expect<'_>,
    out: &mut Vec<(u64, BlockPtr)>,
    journal: &mut Option<(Key, bool)>,
) -> io::Result<Result<(), String>> {
    let n = match verify(image, slot, expect)? {
        Ok(n) => n,
        Err(reason) => return Ok(Err(reason)),
    };
    let range_lo = Key { object: ROOT_OBJECT, ty: ROOT_TYPE, offset: 0 };
    let range_hi = Key { object: ROOT_OBJECT, ty: ROOT_TYPE, offset: u64::MAX };
    if n.level == 0 {
        for item in node::leaf_items(&n) {
            if let Some((_, found)) = journal.as_mut().filter(|(key, _)| item.key == *key) {
                *found = item.payload(&n).is_some_and(|p| {
                    p.len() == 16
                        && u32_at(p, 0) == 1
                        && p[4..8] == [JOURNAL_REF_KIND, 0, 0, 0]
                        && (1..=slot.generation).contains(&u64_at(p, 8))
                });
            }
            if item.key.object != ROOT_OBJECT || item.key.ty != ROOT_TYPE {
                continue;
            }
            if let Some(payload) = item.payload(&n).filter(|p| p.len() >= 24) {
                out.push((item.key.offset, BlockPtr::parse(payload, 0)));
            }
        }
        return Ok(Ok(()));
    }
    let entries = node::entries(&n);
    for (i, entry) in entries.iter().enumerate() {
        let next = entries.get(i + 1).map(|e| e.key);
        let may_hold = entry.key <= range_hi && next.is_none_or(|k| k > range_lo)
            || journal.is_some_and(|(key, _)| entry.key <= key && next.is_none_or(|k| k > key));
        if !may_hold {
            continue;
        }
        let child = Expect {
            addr: entry.child,
            tree: TREE_SPACE,
            generation: Some(entry.generation),
            csum: Some(entry.csum),
            level: Some((n.level - 1, "N3")),
            uuid: &slot.uuid,
        };
        if let Err(reason) = find_candidate_items(image, slot, &child, out, journal)? {
            return Ok(Err(reason));
        }
    }
    Ok(Ok(()))
}
