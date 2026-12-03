//! Checks for R1 (phase 3 gap plan, section 18): resolving a symbol reads
//! its name once when the requester defines it, and dladdr reads only the
//! name it reports. The work counters count passes over name bytes.
use super::l1_checks::{Elf, INNER, INNER_BIAS, OUTER, OUTER_BIAS};
use super::*;
use crate::work::measure;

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
