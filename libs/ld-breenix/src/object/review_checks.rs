use super::*;
use crate::{elf::PROGRAM_HEADERS_READ, symbol_hash::HASH_COMPUTATIONS};
use std::{
    boxed::Box,
    format,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
    vec,
};

fn fixtures() -> &'static Path {
    static FIXTURES: OnceLock<PathBuf> = OnceLock::new();
    FIXTURES.get_or_init(|| {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("review-fixtures-{}", std::process::id()));
        let script =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/dynamic/build.sh");
        let result = Command::new(script).arg(&path).output().unwrap();
        assert!(result.status.success(), "{result:?}");
        path
    })
}

#[test]
fn sysv_scope_hashes_a_name_only_with_sysv() {
    let outer = fs::read(fixtures().join("lib/libouter.so")).unwrap();
    let inner = fs::read(fixtures().join("lib/private/libinner.so")).unwrap();
    let scope = [
        Object::parse(b"/outer.so", &outer, 0x4000_0000).unwrap(),
        Object::parse(b"/inner.so", &inner, 0x5000_0000).unwrap(),
    ];
    HASH_COMPUTATIONS.set((0, 0));
    let mut resolver = Resolver::new(&scope);
    assert_eq!(resolver.lookup(b"inner_data").unwrap().unwrap().0, 1);
    assert_eq!(
        HASH_COMPUTATIONS.get(),
        (0, 1),
        "(GNU, SysV) hash computations"
    );
}

#[test]
fn mapped_relocations_read_no_program_headers() {
    let disk = fs::read(fixtures().join("fixture")).unwrap();
    let get = |offset| u64::from_le_bytes(disk[offset..offset + 8].try_into().unwrap());
    let phoff = get(32) as usize;
    let phnum = u16::from_le_bytes(disk[56..58].try_into().unwrap()) as usize;
    let headers = &disk[phoff..phoff + phnum * 56];
    let mut mapped = vec![0u8; 0x10000];
    for offset in (phoff..phoff + phnum * 56).step_by(56) {
        if disk[offset..offset + 4] == 1u32.to_le_bytes() {
            let src = get(offset + 8) as usize;
            let dst = get(offset + 16) as usize;
            let len = get(offset + 32) as usize;
            mapped[dst..dst + len].copy_from_slice(&disk[src..src + len]);
        }
    }
    let bias = mapped.as_ptr() as u64;
    let snapshot = |size, initialize: &mut dyn FnMut(&mut [u8])| {
        let mut bytes = vec![0; size].into_boxed_slice();
        initialize(&mut bytes);
        Some(&*Box::leak(bytes))
    };
    // SAFETY: the dynamic data and all file-backed PT_LOADs point into mapped.
    let root = unsafe { Object::from_mapped(b"/fixture", headers, bias, bias + get(24), snapshot) }
        .unwrap();
    let outer = fs::read(fixtures().join("lib/libouter.so")).unwrap();
    let inner = fs::read(fixtures().join("lib/private/libinner.so")).unwrap();
    let scope = [
        root,
        Object::parse(b"/outer.so", &outer, 0x4000_0000).unwrap(),
        Object::parse(b"/inner.so", &inner, 0x5000_0000).unwrap(),
    ];
    PROGRAM_HEADERS_READ.set(0);
    let mut writes = 0;
    root.relocate(&scope, |_| writes += 1).unwrap();
    assert!(writes > 1);
    assert_eq!(PROGRAM_HEADERS_READ.get(), 0);
}
