//! Checks for the L1 relocation fast paths (phase 3 gap plan, U4). Each
//! fixture is a real linker output whose RELA records or DT_RELACOUNT are
//! rewritten in memory to reach one case.
use super::*;
use std::{
    collections::BTreeMap,
    format,
    fs,
    path::{Path, PathBuf},
    process::Command,
    string::{String, ToString},
    sync::OnceLock,
    vec::Vec,
};

const DT_RELACOUNT: u64 = 0x6fff_fff9;
pub(super) const OUTER: &[u8] = b"/outer.so";
pub(super) const INNER: &[u8] = b"/inner.so";
pub(super) const OUTER_BIAS: u64 = 0x4000_0000;
pub(super) const INNER_BIAS: u64 = 0x5000_0000;

fn fixtures(arch: &'static str) -> &'static Path {
    static AARCH64: OnceLock<PathBuf> = OnceLock::new();
    static X86_64: OnceLock<PathBuf> = OnceLock::new();
    let (cell, hash) = match arch {
        "aarch64" => (&AARCH64, "both"),
        _ => (&X86_64, "sysv"),
    };
    cell.get_or_init(|| {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("l1-fixtures-{arch}-{}", std::process::id()));
        let script =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/dynamic/build.sh");
        let result = Command::new(script).arg(&path).arg(arch).arg(hash).output().unwrap();
        assert!(result.status.success(), "{result:?}");
        path
    })
}

/// A fixture's bytes, with the few ELF64 fields these checks rewrite.
pub(super) struct Elf {
    pub(super) bytes: Vec<u8>,
    pub(super) symbols: BTreeMap<String, u64>,
}

impl Elf {
    pub(super) fn read(arch: &'static str, name: &str) -> Self {
        let dir = fixtures(arch);
        let symbols = fs::read_to_string(dir.join(format!("{name}.nm")))
            .unwrap()
            .lines()
            .map(|line| {
                let fields: Vec<_> = line.split_whitespace().collect();
                (fields[0].to_string(), u64::from_str_radix(fields[2], 16).unwrap())
            })
            .collect();
        Self { bytes: fs::read(dir.join(name)).unwrap(), symbols }
    }

    pub(super) fn word(&self, offset: usize) -> u64 {
        u64::from_le_bytes(self.bytes[offset..offset + 8].try_into().unwrap())
    }

    pub(super) fn put(&mut self, offset: usize, value: u64) {
        self.bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    /// (kind, flags, file offset, address, file size, memory size) per header.
    fn headers(&self) -> Vec<(u32, u32, u64, u64, u64, u64)> {
        let phoff = self.word(32) as usize;
        let count = u16::from_le_bytes(self.bytes[56..58].try_into().unwrap()) as usize;
        (0..count)
            .map(|index| {
                let at = phoff + index * 56;
                let kind = u32::from_le_bytes(self.bytes[at..at + 4].try_into().unwrap());
                let flags = u32::from_le_bytes(self.bytes[at + 4..at + 8].try_into().unwrap());
                (kind, flags, self.word(at + 8), self.word(at + 16), self.word(at + 32), self.word(at + 40))
            })
            .collect()
    }

    /// The link-time [start, end) of each writable PT_LOAD, in header order.
    fn writable(&self) -> Vec<(u64, u64)> {
        self.headers()
            .into_iter()
            .filter(|&(kind, flags, ..)| kind == 1 && flags & 2 != 0)
            .map(|(_, _, _, address, _, size)| (address, address + size))
            .collect()
    }

    pub(super) fn file_offset(&self, address: u64) -> usize {
        self.headers()
            .into_iter()
            .find(|&(kind, _, _, start, size, _)| kind == 1 && (start..start + size).contains(&address))
            .map(|(_, _, offset, start, ..)| (offset + address - start) as usize)
            .unwrap()
    }

    /// The file offset of the value word of a dynamic tag.
    pub(super) fn tag(&self, tag: u64) -> usize {
        let (_, _, start, ..) = self.headers().into_iter().find(|header| header.0 == 2).unwrap();
        (start as usize..)
            .step_by(16)
            .take_while(|&at| self.word(at) != 0)
            .find(|&at| self.word(at) == tag)
            .map(|at| at + 8)
            .unwrap()
    }

    /// The file offset of `.rela.dyn` record `index`.
    fn rela(&self, index: usize) -> usize {
        let start = self.file_offset(self.word(self.tag(DT_RELA)));
        assert!(index < (self.word(self.tag(DT_RELASZ)) / RELA_SIZE) as usize);
        start + index * RELA_SIZE as usize
    }

    fn set_rela(&mut self, index: usize, offset: u64, info: u64, addend: i64) {
        let at = self.rela(index);
        self.put(at, offset);
        self.put(at + 8, info);
        self.put(at + 16, addend as u64);
    }

    fn set_relacount(&mut self, count: u64) {
        let at = self.tag(DT_RELACOUNT);
        self.put(at, count);
    }
}

fn relative(arch: &str) -> u64 {
    match arch {
        "aarch64" => u64::from(R_AARCH64_RELATIVE),
        _ => u64::from(R_X86_64_RELATIVE),
    }
}

fn relocate<'a>(scope: &[Object<'a>], slot: usize) -> Result<Vec<Patch>, Error<'a>> {
    let mut patches = Vec::new();
    scope[slot].relocate(scope, |patch| patches.push(patch))?;
    Ok(patches)
}

/// Rewrite the first four `.rela.dyn` records of libouter.so as RELATIVE
/// records that start and end each writable PT_LOAD, and return their
/// (target, addend) pairs. Records 4 and 5 stay the linker's symbolic ones.
fn relative_run(outer: &mut Elf, arch: &str) -> [(u64, i64); 4] {
    let writable = outer.writable();
    assert_eq!(writable.len(), 2, "libouter.so has two writable loads");
    let last = |(_, end): (u64, u64)| (end - 8) & !7;
    let run = [
        (writable[0].0, 0x40),
        (last(writable[0]), -8),
        (writable[1].0, 0x7fff_0000),
        (last(writable[1]), 0),
    ];
    for (index, &(target, addend)) in run.iter().enumerate() {
        outer.set_rela(index, target, relative(arch), addend);
    }
    run
}

#[test]
fn relacount_run_writes_what_the_generic_path_writes() {
    for arch in ["aarch64", "x86_64"] {
        let inner = Elf::read(arch, "lib/private/libinner.so");
        let mut outer = Elf::read(arch, "lib/libouter.so");
        let run = relative_run(&mut outer, arch);
        let mut results = Vec::new();
        // 0 leaves the records to the generic path. 4 is the run itself.
        for count in [0, 4] {
            outer.set_relacount(count);
            let outer_bytes = outer.bytes.clone();
            let scope = [
                Object::parse(OUTER, &outer_bytes, OUTER_BIAS).unwrap(),
                Object::parse(INNER, &inner.bytes, INNER_BIAS).unwrap(),
            ];
            let patches = relocate(&scope, 0).unwrap();
            for (patch, &(target, addend)) in patches.iter().zip(&run) {
                assert_eq!(
                    *patch,
                    Patch {
                        address: OUTER_BIAS + target,
                        value: OUTER_BIAS.wrapping_add_signed(addend),
                    },
                    "{arch} RELACOUNT {count}"
                );
            }
            results.push(patches);
        }
        assert_eq!(results[0].len(), 7, "{arch}: 6 RELA and 1 PLT record");
        assert_eq!(results[0], results[1], "{arch}");
        if arch == "aarch64" {
            // Records 4 and 5 are libouter's own GLOB_DAT for outer_data and choice.
            let own = |name: &str| OUTER_BIAS + outer.symbols[name];
            assert_eq!(results[1][4].value, own("outer_data"));
            assert_eq!(results[1][5].value, own("choice"));
        }
    }
}

#[test]
fn relative_record_outside_writable_loads_is_rejected_in_the_run() {
    for arch in ["aarch64", "x86_64"] {
        let inner = Elf::read(arch, "lib/private/libinner.so");
        let mut outer = Elf::read(arch, "lib/libouter.so");
        relative_run(&mut outer, arch);
        let writable = outer.writable();
        let read_only = outer.word(outer.tag(DT_RELA));
        let relative = relative(arch);
        let mut cases = std::vec![
            // (r_offset, r_info, r_addend, expected error)
            (writable[0].1, relative, 0, ErrorKind::Bounds),
            (writable[0].1 - 4, relative, 0, ErrorKind::Bounds),
            (writable[1].1, relative, 0, ErrorKind::Bounds),
            (read_only, relative, 0, ErrorKind::Bounds),
            (u64::MAX - 7, relative, 0, ErrorKind::Bounds),
            (writable[0].0, relative, -(OUTER_BIAS as i64) - 1, ErrorKind::InvalidRelocation),
            (writable[0].0, relative | 1 << 32, 0, ErrorKind::InvalidRelocation),
        ];
        if arch == "aarch64" {
            cases.push((writable[0].0 + 4, relative, 0, ErrorKind::InvalidRelocation));
        }
        let record = outer.rela(1) as u64;
        for (target, info, addend, kind) in cases {
            outer.set_rela(1, target, info, addend);
            for count in [0, 4] {
                outer.set_relacount(count);
                let outer_bytes = outer.bytes.clone();
                let scope = [
                    Object::parse(OUTER, &outer_bytes, OUTER_BIAS).unwrap(),
                    Object::parse(INNER, &inner.bytes, INNER_BIAS).unwrap(),
                ];
                assert_eq!(
                    relocate(&scope, 0),
                    Err(Error { object: OUTER, offset: record, kind, detail: b"" }),
                    "{arch} RELACOUNT {count} target {target:#x} info {info:#x}"
                );
            }
        }
    }
}

#[test]
fn relacount_past_the_relative_records_leaves_symbolic_records_symbolic() {
    for arch in ["aarch64", "x86_64"] {
        let inner = Elf::read(arch, "lib/private/libinner.so");
        let mut outer = Elf::read(arch, "lib/libouter.so");
        relative_run(&mut outer, arch);
        // A second layout puts a symbolic record inside the counted run.
        let mut interleaved = Elf { bytes: outer.bytes.clone(), symbols: outer.symbols.clone() };
        let (one, four) = (interleaved.rela(1), interleaved.rela(4));
        let (first, second) = (interleaved.bytes[one..one + 24].to_vec(), interleaved.bytes[four..four + 24].to_vec());
        interleaved.bytes[one..one + 24].copy_from_slice(&second);
        interleaved.bytes[four..four + 24].copy_from_slice(&first);
        for elf in [&mut outer, &mut interleaved] {
            let mut results = Vec::new();
            // 6 counts the 6 .rela.dyn records and 7, 1000 and u64::MAX count
            // past the table. 2 stops inside the RELATIVE records.
            for count in [0, 2, 4, 6, 7, 1000, u64::MAX] {
                elf.set_relacount(count);
                let bytes = elf.bytes.clone();
                let scope = [
                    Object::parse(OUTER, &bytes, OUTER_BIAS).unwrap(),
                    Object::parse(INNER, &inner.bytes, INNER_BIAS).unwrap(),
                ];
                results.push(relocate(&scope, 0).unwrap());
            }
            assert_eq!(results[0].len(), 7);
            for (patches, count) in results.iter().zip([0, 2, 4, 6, 7, 1000, u64::MAX]) {
                assert_eq!(*patches, results[0], "{arch} RELACOUNT {count}");
            }
            if arch == "aarch64" {
                let data = OUTER_BIAS + elf.symbols["outer_data"];
                let choice = OUTER_BIAS + elf.symbols["choice"];
                let values: Vec<_> = results[0].iter().map(|patch| patch.value).collect();
                assert!(values.contains(&data) && values.contains(&choice), "{values:x?}");
            }
        }
    }
}

#[test]
fn relacount_pass_takes_exactly_the_leading_relative_records() {
    for arch in ["aarch64", "x86_64"] {
        let inner = Elf::read(arch, "lib/private/libinner.so");
        let mut outer = Elf::read(arch, "lib/libouter.so");
        relative_run(&mut outer, arch);
        // Swapping records 1 and 4 leaves one leading RELATIVE record.
        let mut interleaved = Elf { bytes: outer.bytes.clone(), symbols: outer.symbols.clone() };
        let (one, four) = (interleaved.rela(1), interleaved.rela(4));
        let (first, second) = (interleaved.bytes[one..one + 24].to_vec(), interleaved.bytes[four..four + 24].to_vec());
        interleaved.bytes[one..one + 24].copy_from_slice(&second);
        interleaved.bytes[four..four + 24].copy_from_slice(&first);
        for (elf, leading) in [(&mut outer, 4u64), (&mut interleaved, 1)] {
            for count in [0, 1, 2, 4, 6, 7, 1000, u64::MAX] {
                elf.set_relacount(count);
                let bytes = elf.bytes.clone();
                let scope = [
                    Object::parse(OUTER, &bytes, OUTER_BIAS).unwrap(),
                    Object::parse(INNER, &inner.bytes, INNER_BIAS).unwrap(),
                ];
                GENERIC_RECORDS.set(0);
                let patches = relocate(&scope, 0).unwrap();
                assert_eq!(patches.len(), 7, "{arch}: 6 RELA and 1 PLT record");
                assert_eq!(
                    GENERIC_RECORDS.get(),
                    7 - count.min(leading) as usize,
                    "{arch}: {leading} leading RELATIVE records, RELACOUNT {count}"
                );
            }
        }
    }
}

#[test]
fn bloom_positive_object_without_the_name_does_not_hide_its_definer() {
    use crate::symbol_hash::SymbolName;
    assert_eq!(SymbolName::new(b"Ez").gnu(), SymbolName::new(b"FY").gnu());
    for arch in ["aarch64", "x86_64"] {
        let first = Elf::read(arch, "libcollide-first.so");
        let second = Elf::read(arch, "libcollide-second.so");
        let at = |elf: &Elf, bias: u64, name: &str| bias + elf.symbols[name];
        // first defines Ez, so its Bloom words and chain accept FY's hash.
        let scope = [
            Object::parse(OUTER, &first.bytes, OUTER_BIAS).unwrap(),
            Object::parse(INNER, &second.bytes, INNER_BIAS).unwrap(),
        ];
        assert_eq!(scope[0].lookup(b"FY"), Ok(None), "{arch}");
        assert_eq!(Object::lookup_scope(scope, b"FY"), Ok(Some(at(&second, INNER_BIAS, "FY"))));
        assert_eq!(Object::lookup_scope(scope, b"Ez"), Ok(Some(at(&first, OUTER_BIAS, "Ez"))));
        let slots: BTreeMap<_, _> = relocate(&scope, 1)
            .unwrap()
            .into_iter()
            .map(|patch| (patch.address, patch.value))
            .collect();
        let slot = |name: &str| slots[&at(&second, INNER_BIAS, name)];
        assert_eq!(slot("ez_slot"), at(&first, OUTER_BIAS, "Ez"), "{arch}: Ez is interposed");
        assert_eq!(slot("fy_slot"), at(&second, INNER_BIAS, "FY"), "{arch}");
        assert_eq!(slot("fy_again"), at(&second, INNER_BIAS, "FY"), "{arch}");

        // In the other order second's own Ez is first.
        let reversed = [scope[1], scope[0]];
        let slots: BTreeMap<_, _> = relocate(&reversed, 0)
            .unwrap()
            .into_iter()
            .map(|patch| (patch.address, patch.value))
            .collect();
        assert_eq!(slots[&at(&second, INNER_BIAS, "ez_slot")], at(&second, INNER_BIAS, "Ez"));
    }
}

/// The `.rela.dyn` record whose r_offset is the named object's address.
fn record_at(elf: &Elf, name: &str) -> usize {
    let target = elf.symbols[name];
    let count = (elf.word(elf.tag(DT_RELASZ)) / RELA_SIZE) as usize;
    (0..count).find(|&index| elf.word(elf.rela(index)) == target).unwrap()
}

/// libinner.so with choice_slot's record rewritten to name dso_choice, so
/// two records name one symbol index that libouter.so also defines.
fn inner_with_repeated_index(arch: &'static str) -> Elf {
    let mut inner = Elf::read(arch, "lib/private/libinner.so");
    let dso = inner.rela(record_at(&inner, "dso_slot"));
    let choice = inner.rela(record_at(&inner, "choice_slot"));
    let info = inner.word(dso + 8);
    inner.put(choice + 8, info);
    inner
}

#[test]
fn repeated_symbol_index_binds_to_the_first_definition_in_scope() {
    for arch in ["aarch64", "x86_64"] {
        let outer = Elf::read(arch, "lib/libouter.so");
        let inner = inner_with_repeated_index(arch);
        let outer_object = Object::parse(OUTER, &outer.bytes, OUTER_BIAS).unwrap();
        let inner_object = Object::parse(INNER, &inner.bytes, INNER_BIAS).unwrap();
        for (scope, slot, definer) in [
            ([outer_object, inner_object], 1, OUTER_BIAS + outer.symbols["dso_choice"]),
            ([inner_object, outer_object], 0, INNER_BIAS + inner.symbols["dso_choice"]),
        ] {
            let slots: BTreeMap<_, _> = relocate(&scope, slot)
                .unwrap()
                .into_iter()
                .map(|patch| (patch.address, patch.value))
                .collect();
            for name in ["dso_slot", "choice_slot"] {
                assert_eq!(slots[&(INNER_BIAS + inner.symbols[name])], definer, "{arch} {name}");
            }
        }
    }
}

#[test]
fn weak_undefined_symbol_resolves_to_zero_at_each_record() {
    for arch in ["aarch64", "x86_64"] {
        let inner = Elf::read(arch, "lib/private/libinner.so");
        let mut outer = Elf::read(arch, "lib/libouter.so");
        // weak_slot's word record (ABS64 or R_X86_64_64) is S + A. The GOT
        // record for the same index comes first; give the word an addend.
        let word = record_at(&outer, "weak_slot");
        let at = outer.rela(word);
        outer.put(at + 16, 16);
        let index = outer.word(at + 8) >> 32;
        let count = (outer.word(outer.tag(DT_RELASZ)) / RELA_SIZE) as usize;
        let got: Vec<_> = (0..count)
            .filter(|&record| record != word && outer.word(outer.rela(record) + 8) >> 32 == index)
            .collect();
        assert_eq!(got.len(), 1, "{arch}: one GLOB_DAT record for missing_weak");
        let scope = [
            Object::parse(OUTER, &outer.bytes, OUTER_BIAS).unwrap(),
            Object::parse(INNER, &inner.bytes, INNER_BIAS).unwrap(),
        ];
        let slots: BTreeMap<_, _> = relocate(&scope, 0)
            .unwrap()
            .into_iter()
            .map(|patch| (patch.address, patch.value))
            .collect();
        let target = |record: usize| OUTER_BIAS + outer.word(outer.rela(record));
        assert_eq!(slots[&target(got[0])], 0, "{arch}: GLOB_DAT of an unresolved weak");
        assert_eq!(slots[&target(word)], 16, "{arch}: S + A with S = 0");
    }
}

#[test]
fn relocation_searches_the_loads_once_per_segment_change() {
    use crate::elf::LOAD_SEARCHES;
    for arch in ["aarch64", "x86_64"] {
        let inner = Elf::read(arch, "lib/private/libinner.so");
        let mut outer = Elf::read(arch, "lib/libouter.so");
        relative_run(&mut outer, arch);
        outer.set_relacount(4);
        let writable = outer.writable();
        let scope = [
            Object::parse(OUTER, &outer.bytes, OUTER_BIAS).unwrap(),
            Object::parse(INNER, &inner.bytes, INNER_BIAS).unwrap(),
        ];
        LOAD_SEARCHES.set(0);
        let patches = relocate(&scope, 0).unwrap();
        let searches = LOAD_SEARCHES.get();
        let segments: Vec<_> = patches
            .iter()
            .map(|patch| {
                let link = patch.address - OUTER_BIAS;
                writable.iter().position(|&(start, end)| (start..end).contains(&link)).unwrap()
            })
            .collect();
        let changes = 1 + segments.windows(2).filter(|pair| pair[0] != pair[1]).count();
        assert_eq!(
            searches, changes,
            "{arch}: {} records in segments {segments:?}",
            patches.len()
        );
    }
}

#[test]
fn repeated_symbol_index_is_hashed_once() {
    use crate::symbol_hash::HASH_COMPUTATIONS;
    let outer = Elf::read("aarch64", "lib/libouter.so");
    let inner = inner_with_repeated_index("aarch64");
    let scope = [
        Object::parse(OUTER, &outer.bytes, OUTER_BIAS).unwrap(),
        Object::parse(INNER, &inner.bytes, INNER_BIAS).unwrap(),
    ];
    HASH_COMPUTATIONS.set((0, 0));
    relocate(&scope, 1).unwrap();
    // libinner's records name dso_choice twice and inner_data once; both
    // objects prefer GNU hash.
    assert_eq!(HASH_COMPUTATIONS.get(), (2, 0), "(GNU, SysV) hash computations");
}

#[test]
fn gnu_hash_matches_its_bytewise_definition() {
    use crate::symbol_hash::SymbolName;
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut name = Vec::new();
    for length in 0..=300 {
        name.clear();
        for _ in 0..length {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            name.push((state >> 56) as u8 | 1);
        }
        // Ali Bahrami's GNU hash: h = h * 33 + c from 5381, modulo 2^32.
        let expected = name
            .iter()
            .fold(5381u32, |hash, &byte| hash.wrapping_mul(33).wrapping_add(u32::from(byte)));
        assert_eq!(SymbolName::new(&name).gnu(), expected, "length {length}");
    }
}
