//! Checks for R1 (phase 3 gap plan, section 18): resolving a symbol reads
//! its name once when the requester defines it, and dladdr reads only the
//! name it reports. The work counters count passes over name bytes.
use super::l1_checks::{Elf, INNER, INNER_BIAS, OUTER, OUTER_BIAS};
use super::*;
use crate::work::measure;
use std::{format, vec::Vec};

fn index_of(object: &Object<'_>, name: &str) -> u64 {
    (1..object.symbol_count)
        .find(|&index| object.symbol(index).unwrap().name == name.as_bytes())
        .unwrap()
}

/// librustc_driver resolves 13,627 of its 13,971 scope lookups to its own
/// definition. With a GNU hash table that is one NUL-finding hash pass over
/// the name, with no compare of the name against itself.
#[test]
fn a_symbol_its_requester_defines_reads_its_name_once() {
    let inner = Elf::read("aarch64", "lib/private/libinner.so");
    let outer = Elf::read("aarch64", "lib/libouter.so");
    let inner_object = Object::parse(INNER, &inner.bytes, INNER_BIAS).unwrap();
    let outer_object = Object::parse(OUTER, &outer.bytes, OUTER_BIAS).unwrap();
    let scope = [inner_object, outer_object];
    for name in ["dso_choice", "inner_data", "dso_slot", "choice_slot", "inner_function"] {
        let index = index_of(&inner_object, name);
        let (value, work) =
            measure(|| inner_object.resolve(&mut Resolver::new(&scope), index, 0).unwrap());
        assert_eq!(value, INNER_BIAS + inner.symbols[name], "{name}");
        assert_eq!(
            (work.name_reads(), work.name_read_bytes()),
            (1, name.len() + 1),
            "{name}: {work:?}"
        );
    }
}

/// A definition earlier in scope (interposition) or in a dependency is a
/// different string, so it is compared once, after the one hashing pass.
#[test]
fn a_symbol_another_object_defines_reads_its_name_twice() {
    let inner = Elf::read("aarch64", "lib/private/libinner.so");
    let outer = Elf::read("aarch64", "lib/libouter.so");
    let inner_object = Object::parse(INNER, &inner.bytes, INNER_BIAS).unwrap();
    let outer_object = Object::parse(OUTER, &outer.bytes, OUTER_BIAS).unwrap();
    let scope = [outer_object, inner_object];
    for name in ["dso_choice", "choice"] {
        let index = index_of(&inner_object, name);
        let (value, work) =
            measure(|| inner_object.resolve(&mut Resolver::new(&scope), index, 0).unwrap());
        assert_eq!(value, OUTER_BIAS + outer.symbols[name], "{name}");
        assert_eq!(
            (work.name_reads(), work.name_read_bytes()),
            (2, 2 * (name.len() + 1)),
            "{name}: {work:?}"
        );
    }
}

/// Relocation notes each object whose definitions it took, by its place in the
/// scope. dlopen makes the object wait for those, whether it names them or not.
#[test]
fn relocation_notes_the_objects_that_symbols_are_bound_to() {
    for arch in ["aarch64", "x86_64"] {
        let inner = Elf::read(arch, "lib/private/libinner.so");
        let outer = Elf::read(arch, "lib/libouter.so");
        let inner_object = Object::parse(INNER, &inner.bytes, INNER_BIAS).unwrap();
        let outer_object = Object::parse(OUTER, &outer.bytes, OUTER_BIAS).unwrap();
        // The second copy of inner defines nothing first.
        let unused = Object::parse(b"/unused.so", &inner.bytes, 2 * INNER_BIAS).unwrap();
        for (object, scope, bound) in [
            // inner takes choice from outer, which it does not name.
            (inner_object, [inner_object, unused, outer_object], 0b101),
            (outer_object, [outer_object, inner_object, unused], 0b011),
        ] {
            let mut resolver = Resolver::new(&scope);
            object.relocate_initial(&mut resolver, |_| ()).unwrap();
            assert_eq!(resolver.bound, bound, "{arch}");
        }
    }
}

/// dladdr's nearest-symbol search reads the reported name and no other.
#[test]
fn nearest_symbol_reads_only_the_name_it_reports() {
    for arch in ["aarch64", "x86_64"] {
        let inner = Elf::read(arch, "lib/private/libinner.so");
        let object = Object::parse(INNER, &inner.bytes, INNER_BIAS).unwrap();
        let function = INNER_BIAS + inner.symbols["inner_function"];
        let (found, work) = measure(|| object.nearest_symbol(function + 4));
        let (_, nearest) = found.unwrap();
        assert_eq!(nearest, Some((b"inner_function".as_slice(), function)), "{arch}");
        assert_eq!(
            (work.nul_scans, work.nul_scan_bytes),
            (1, b"inner_function".len() + 1),
            "{arch}: {} dynamic symbols, {work:?}",
            object.symbol_count
        );
    }
}

/// The combined NUL search and hash finds the same length as a byte search
/// and the same hash as the byte-at-a-time GNU definition, for a NUL at each
/// position of a word and for bytes with the high bit set.
#[test]
fn scan_name_matches_a_byte_search_and_the_gnu_definition() {
    use crate::symbol_hash::scan_name;
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut tail = Vec::new();
    for length in 0..=80 {
        for filler in [0x01u8, 0x7f, 0x80, 0x81, 0xff] {
            tail.clear();
            for _ in 0..length {
                state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                let byte = (state >> 56) as u8;
                tail.push(if byte == 0 { filler } else { byte });
            }
            tail.extend_from_slice(&[0, filler, 0, filler]);
            let expected = tail[..length]
                .iter()
                .fold(5381u32, |hash, &byte| hash.wrapping_mul(33).wrapping_add(u32::from(byte)));
            assert_eq!(scan_name(&tail), Some((length, expected)), "length {length} filler {filler:#x}");
            assert_eq!(scan_name(&tail[..length]), None, "length {length}: no terminator");
        }
    }
}

/// A query that starts at a candidate's own name but stops short of its
/// terminator is a different name, even when its hash matches.
#[test]
fn a_query_at_a_names_address_matches_only_up_to_its_terminator() {
    use crate::symbol_hash::SymbolName;
    for arch in ["aarch64", "x86_64"] {
        let inner = Elf::read(arch, "lib/private/libinner.so");
        let object = Object::parse(INNER, &inner.bytes, INNER_BIAS).unwrap();
        let name = object.symbol(index_of(&object, "inner_function")).unwrap().name;
        let full = SymbolName::new(name);
        let found = object.lookup_symbol(&full).unwrap().unwrap();
        assert_eq!(found.name.as_ptr(), name.as_ptr(), "{arch}");
        // The prefix carries the full name's hashes, so the table offers
        // inner_function as a candidate for it.
        let prefix = SymbolName::with_hashes(&name[..5], full.gnu(), full.sysv());
        assert!(object.lookup_symbol(&prefix).unwrap().is_none(), "{arch}");
    }
}

/// dladdr's choice as main made it: the named, non-absolute symbols whose
/// names are terminated, the last of equal addresses winning.
fn nearest_by_full_search(object: Object<'_>, address: u64, base: u64) -> Option<(Vec<u8>, u64)> {
    (1..object.symbol_count)
        .filter_map(|index| {
            let symbol = object.symbol(index).ok()?;
            let value = object.symbol_address(symbol).ok()?;
            (value >= base && value <= address && !symbol.name.is_empty() && symbol.section != SHN_ABS)
                .then_some((symbol.name.to_vec(), value))
        })
        .max_by_key(|&(_, value)| value)
}

/// Rewrites of libinner's dynamic symbol and string tables that reach the
/// choice's edge cases: several symbols at one address, and a chosen name
/// with no terminator, which sends the search back to the full scan.
#[test]
fn nearest_symbol_chooses_what_the_full_search_chooses() {
    for arch in ["aarch64", "x86_64"] {
        let original = Elf::read(arch, "lib/private/libinner.so");
        let symtab = original.file_offset(original.word(original.tag(DT_SYMTAB)));
        let strtab = original.file_offset(original.word(original.tag(DT_STRTAB)));
        let strsz = original.word(original.tag(DT_STRSZ)) as usize;
        let parsed = Object::parse(INNER, &original.bytes, INNER_BIAS).unwrap();
        let count = parsed.symbol_count as usize;
        let function = index_of(&parsed, "inner_function") as usize;
        let others: Vec<usize> = (1..count).filter(|&index| index != function).collect();
        let entry = |index: usize| symtab + 24 * index;

        let mut variants = Vec::new();
        // Each other symbol in turn aliases inner_function's address,
        // before or after it in table order.
        for &alias in &others {
            let mut elf = Elf::read(arch, "lib/private/libinner.so");
            let at = entry(function);
            let fields = elf.bytes[at + 4..at + 24].to_vec();
            elf.bytes[entry(alias) + 4..entry(alias) + 24].copy_from_slice(&fields);
            variants.push((format!("alias {alias}"), elf));
        }
        // A symbol just above inner_function whose name runs off the end of
        // the string table.
        for &unterminated in &others {
            let mut elf = Elf::read(arch, "lib/private/libinner.so");
            let at = entry(function);
            let fields = elf.bytes[at + 4..at + 24].to_vec();
            let target = entry(unterminated);
            elf.bytes[target + 4..target + 24].copy_from_slice(&fields);
            let value = elf.word(target + 8) + 2;
            elf.put(target + 8, value);
            elf.bytes[strtab + strsz - 1] = b'x';
            elf.bytes[target..target + 4].copy_from_slice(&((strsz - 1) as u32).to_le_bytes());
            variants.push((format!("unterminated {unterminated}"), elf));
        }
        for (label, elf) in &variants {
            let object = Object::parse(INNER, &elf.bytes, INNER_BIAS).unwrap();
            let function = INNER_BIAS + original.symbols["inner_function"];
            for address in (function.saturating_sub(64)..function + 64).step_by(2) {
                let Some((base, nearest)) = object.nearest_symbol(address) else {
                    continue;
                };
                assert_eq!(
                    nearest.map(|(name, value)| (name.to_vec(), value)),
                    nearest_by_full_search(object, address, base),
                    "{arch} {label} at {address:#x}"
                );
            }
        }
    }
}
