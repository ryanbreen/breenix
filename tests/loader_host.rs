//! Host model of ELF interpreter handoff (gABI ch. 5 and AMD64 psABI §3.4).
#![cfg(test)]
extern crate alloc;

#[path = "../kernel/src/exec_elf.rs"]
mod exec_elf;
#[path = "../kernel/src/syscall/errno.rs"]
pub mod syscall_errno;
mod syscall {
    pub use crate::syscall_errno as errno;
}
mod fs {
    pub mod errno {
        #[derive(Debug, PartialEq, Eq)]
        pub struct Errno(pub i32);
    }
}

use exec_elf::Headers;
use fs::errno::Errno;
use syscall::errno::{ENOENT, ENOEXEC};

const PROGRAM_BASE: u64 = 0x4000_0000;
const PROGRAM_ENTRY: u64 = PROGRAM_BASE + 0x300;
const INTERP_BASE: u64 = 0x1000;
const INTERP_ENTRY: u64 = INTERP_BASE + 0x400;
const PAGE: u64 = 4096;
const RANDOM: u64 = 0x7fff_feff_fff0;
const EXECFN: u64 = 0x7fff_feff_ffe0;
const PATH: &[u8] = b"/lib/ld-breenix.so\0";
const IDS: [u64; 5] = [1000, 1001, 2000, 2001, 1];
const EM_AARCH64: u16 = 183;

fn put(bytes: &mut [u8], offset: usize, value: &[u8]) {
    bytes[offset..offset + value.len()].copy_from_slice(value);
}

fn elf(kind: u16, base: u64, entry: u64, path: Option<&[u8]>) -> Vec<u8> {
    let mut bytes = vec![0; PAGE as usize];
    let phnum = if path.is_some() { 2u16 } else { 1 };
    put(&mut bytes, 0, b"\x7fELF\x02\x01\x01");
    put(&mut bytes, 16, &kind.to_le_bytes());
    put(&mut bytes, 18, &62u16.to_le_bytes());
    put(&mut bytes, 20, &1u32.to_le_bytes());
    put(&mut bytes, 24, &entry.to_le_bytes());
    put(&mut bytes, 32, &64u64.to_le_bytes());
    put(&mut bytes, 52, &64u16.to_le_bytes());
    put(&mut bytes, 54, &56u16.to_le_bytes());
    put(&mut bytes, 56, &phnum.to_le_bytes());
    if let Some(path) = path {
        put(&mut bytes, 64, &3u32.to_le_bytes()); // PT_INTERP, before PT_LOAD
        put(&mut bytes, 64 + 8, &0x200u64.to_le_bytes());
        put(&mut bytes, 64 + 32, &(path.len() as u64).to_le_bytes());
        put(&mut bytes, 0x200, path);
    }
    let load = 64 + usize::from(phnum - 1) * 56;
    put(&mut bytes, load, &1u32.to_le_bytes()); // PT_LOAD
    put(&mut bytes, load + 4, &5u32.to_le_bytes()); // PF_R | PF_X
    put(&mut bytes, load + 16, &base.to_le_bytes());
    put(&mut bytes, load + 32, &PAGE.to_le_bytes());
    put(&mut bytes, load + 40, &PAGE.to_le_bytes());
    put(&mut bytes, load + 48, &PAGE.to_le_bytes());
    bytes
}

fn read(bytes: &[u8], machine: u16) -> Result<Headers, Errno> {
    Headers::read(
        &bytes[..64],
        bytes.len() as u64,
        machine,
        1 << 47,
        &mut |offset, dst| {
            let offset = offset as usize;
            dst.copy_from_slice(&bytes[offset..offset + dst.len()]);
            Ok(())
        },
    )
}

#[test]
fn interp_handoff_auxv() {
    let mut program = elf(2, PROGRAM_BASE, PROGRAM_ENTRY, Some(PATH));
    let headers = read(&program, 62).expect("read the executable with PT_INTERP");
    assert_eq!(headers.interpreter_path(), Some(&PATH[..PATH.len() - 1]));

    let interpreter = read(&elf(3, INTERP_BASE, INTERP_ENTRY, None), 62).unwrap();
    // The region starts inside the program's load, so placement must skip it.
    let region = PROGRAM_BASE..PROGRAM_BASE + 0x10000;
    let plan = headers
        .exec_plan(Some((&interpreter, region.clone())))
        .unwrap();
    let bias = plan.interpreter_bias().unwrap();
    assert_eq!(bias % PAGE, 0);
    assert!(bias + INTERP_BASE >= PROGRAM_BASE + PAGE);
    assert!(bias + INTERP_BASE + PAGE <= region.end);
    assert_eq!(plan.initial_pc(), INTERP_ENTRY + bias);
    assert_eq!(
        plan.auxv(RANDOM, EXECFN, IDS).collect::<Vec<_>>(),
        [
            (9, PROGRAM_ENTRY),
            (3, PROGRAM_BASE + 64),
            (5, 2),
            (4, 56),
            (6, PAGE),
            (7, bias),
            (0x6000_0000, 0),
            (25, RANDOM),
            (31, EXECFN),
            (11, 1000),
            (12, 1001),
            (13, 2000),
            (14, 2001),
            (23, 1),
            (16, 0),
            (26, 0),
            (51, 2048),
            (0x6000_0002, 1),
            (0, 0),
        ]
    );
    assert!(headers.exec_plan(None).is_err());

    // A pathname must end within the segment, even when the next byte is NUL.
    program[0x200 + PATH.len() - 1] = b'x';
    assert!(matches!(read(&program, 62), Err(Errno(ENOEXEC))));
    put(&mut program, 0x200, PATH);
    put(&mut program, 64 + 32, &(PAGE + 1).to_le_bytes());
    program.resize(2 * PAGE as usize, 0);
    assert!(matches!(read(&program, 62), Err(Errno(ENOEXEC))));
}

/// PT_INTERP holds one NUL-terminated pathname and nothing else (gABI ch. 5),
/// inside the file and at most PATH_MAX bytes long. An error from the file
/// itself is not a format error.
#[test]
fn malformed_interpreter_paths_are_enoexec() {
    let with_segment = |offset: u64, length: u64, bytes: &[u8]| {
        let mut program = elf(2, PROGRAM_BASE, PROGRAM_ENTRY, Some(PATH));
        program.resize(3 * PAGE as usize, 0);
        put(&mut program, PAGE as usize, bytes);
        put(&mut program, 64 + 8, &offset.to_le_bytes());
        put(&mut program, 64 + 32, &length.to_le_bytes());
        program
    };
    let mut longest = vec![b'a'; PAGE as usize];
    longest[PAGE as usize - 1] = 0;
    let headers = read(&with_segment(PAGE, PAGE, &longest), 62).unwrap();
    assert_eq!(headers.interpreter_path(), Some(&longest[..PAGE as usize - 1]));
    for (offset, length, bytes, what) in [
        (PAGE, 0, &b""[..], "an empty segment"),
        (PAGE, 1, b"\0", "an empty pathname"),
        (PAGE, 5, b"/a\0b\0", "a NUL inside"),
        (PAGE, 4, b"/a\0\0", "two NULs at the end"),
        (3 * PAGE - 2, 4, b"", "a segment that ends past the file"),
        (u64::MAX - 1, 4, b"", "an end that overflows"),
        (PAGE, u64::MAX, b"", "a length that overflows"),
    ] {
        assert!(matches!(read(&with_segment(offset, length, bytes), 62), Err(Errno(ENOEXEC))), "{what}");
    }
    let program = with_segment(PAGE, 3, b"/a\0");
    let refused = Headers::read(&program[..64], program.len() as u64, 62, 1 << 47, &mut |offset, dst| {
        if offset == PAGE {
            return Err(Errno(5));
        }
        let offset = offset as usize;
        dst.copy_from_slice(&program[offset..offset + dst.len()]);
        Ok(())
    });
    assert!(matches!(refused, Err(Errno(5))), "a read error passes through");
}

fn arm_elf(kind: u16, base: u64, entry: u64, path: Option<&[u8]>) -> Vec<u8> {
    let mut bytes = elf(kind, base, entry, path);
    put(&mut bytes, 18, &EM_AARCH64.to_le_bytes());
    bytes
}

#[test]
fn e6_initial_stack_capability_suffix() {
    for (machine, minimum) in [(62, 2048), (EM_AARCH64, 5120)] {
        for interpreted in [false, true] {
            let path = interpreted.then_some(PATH);
            let mut program = elf(2, PROGRAM_BASE, PROGRAM_ENTRY, path);
            let mut interpreter = elf(3, INTERP_BASE, INTERP_ENTRY, None);
            put(&mut program, 18, &machine.to_le_bytes());
            put(&mut interpreter, 18, &machine.to_le_bytes());
            let program = read(&program, machine).unwrap();
            let interpreter = read(&interpreter, machine).unwrap();
            let region = PROGRAM_BASE..PROGRAM_BASE + 0x10000;
            let plan = program
                .exec_plan(interpreted.then_some((&interpreter, region)))
                .unwrap();
            let words: Vec<_> = plan.auxv(RANDOM, EXECFN, IDS).collect();
            let bytes: Vec<_> = words
                .iter()
                .flat_map(|&(tag, value)| tag.to_le_bytes().into_iter().chain(value.to_le_bytes()))
                .collect();
            let suffix = [(16u64, 0u64), (26, 0), (51, minimum), (0x6000_0002, 1), (0, 0)];
            let expected: Vec<_> = suffix
                .into_iter()
                .flat_map(|(tag, value)| tag.to_le_bytes().into_iter().chain(value.to_le_bytes()))
                .collect();
            assert_eq!(&bytes[bytes.len() - expected.len()..], expected);
            assert_eq!(plan.auxv_size(), bytes.len());
            for (tag, _) in suffix {
                assert_eq!(words.iter().filter(|pair| pair.0 == tag).count(), 1);
            }
            // Controls for the existing credential and interpreter contracts.
            assert_eq!(words.contains(&(7, plan.interpreter_bias().unwrap_or(0))), interpreted);
            assert_eq!(words.iter().find(|pair| pair.0 == 12), Some(&(12, IDS[1])));
        }
    }
}

#[test]
fn interp_handoff_auxv_aarch64() {
    let mut program = arm_elf(2, PROGRAM_BASE, PROGRAM_ENTRY, Some(PATH));
    program.resize(2 * PAGE as usize, 0);
    let headers = read(&program, EM_AARCH64).expect("read the ARM executable with PT_INTERP");
    assert_eq!(headers.interpreter_path(), Some(&PATH[..PATH.len() - 1]));

    let interpreter = arm_elf(3, INTERP_BASE, INTERP_ENTRY, None);
    // Start the placement range inside the program's load.
    let region = PROGRAM_BASE..PROGRAM_BASE + 0x10000;
    let (page, plan, regions) = unsafe {
        // The interpreter has one load. The mapper lends its owned page.
        headers.load_interpreter(
            Box::new([0; PAGE as usize]),
            region.clone(),
            true,
            |path, consume| {
                assert_eq!(path, &PATH[..PATH.len() - 1]);
                consume(interpreter.len() as u64, &mut |offset, dst| {
                    let offset = offset as usize;
                    dst.copy_from_slice(&interpreter[offset..offset + dst.len()]);
                    Ok(())
                }, None)
            },
            |page, image, bias, read, _| {
                image.load_segments(read, |address, flags| {
                    assert_eq!(address + bias, PROGRAM_BASE + PAGE);
                    assert_eq!(flags, 5);
                    Ok(page.as_mut_ptr())
                }, |_, _| {})?;
                Ok(false)
            },
        )
    }.unwrap();
    assert_eq!(&page[..], &interpreter);
    let bias = plan.interpreter_bias().unwrap();
    assert_eq!(bias % PAGE, 0);
    assert!(bias + INTERP_BASE >= PROGRAM_BASE + PAGE);
    assert!(bias + INTERP_BASE + PAGE <= region.end);
    assert_eq!(plan.initial_pc(), INTERP_ENTRY + bias);
    assert!(regions.iter().any(|r| r.start == bias + INTERP_BASE && r.end == r.start + PAGE));
    assert_eq!(
        plan.auxv(RANDOM, EXECFN, IDS).collect::<Vec<_>>(),
        [
            (9, PROGRAM_ENTRY),
            (3, PROGRAM_BASE + 64),
            (5, 2),
            (4, 56),
            (6, PAGE),
            (7, bias),
            (0x6000_0000, 0),
            (25, RANDOM),
            (31, EXECFN),
            (11, 1000),
            (12, 1001),
            (13, 2000),
            (14, 2001),
            (23, 1),
            (16, 0),
            (26, 0),
            (51, 5120),
            (0x6000_0002, 1),
            (0, 0),
        ]
    );
    assert!(headers.exec_plan(None).is_err());

    let interpreter = read(&interpreter, EM_AARCH64).unwrap();
    let pie = arm_elf(3, INTERP_BASE, INTERP_ENTRY, Some(PATH));
    let pie = read(&pie, EM_AARCH64).unwrap().position_program(region.clone()).unwrap();
    let plan = pie.exec_plan(Some((&interpreter, region))).unwrap();
    let auxv: std::collections::BTreeMap<_, _> = plan.auxv(RANDOM, EXECFN, IDS).collect();
    assert_eq!(auxv[&0x6000_0000], PROGRAM_BASE - INTERP_BASE);
    assert_eq!(auxv[&3], PROGRAM_BASE + 64);
    assert_eq!(auxv[&9], PROGRAM_BASE + 0x400);
    assert!(plan.initial_pc() >= PROGRAM_BASE + PAGE);
}

#[test]
fn missing_interp_fails_aarch64() {
    let program = arm_elf(2, PROGRAM_BASE, PROGRAM_ENTRY, Some(PATH));
    let headers = read(&program, EM_AARCH64).expect("read the ARM executable with PT_INTERP");
    let result = unsafe {
        // The missing file must prevent the mapper from being called.
        headers.load_interpreter(
            (),
            PROGRAM_BASE..PROGRAM_BASE + 0x10000,
            true,
            |path, _| {
                assert_eq!(path, &PATH[..PATH.len() - 1]);
                Err(Errno(ENOENT))
            },
            |_, _, _, _, _| panic!("missing interpreter reached the mapper"),
        )
    };
    assert!(matches!(result, Err(Errno(ENOENT))));
}

#[test]
fn interpreter_machine_must_match_program() {
    let arm_program = arm_elf(2, PROGRAM_BASE, PROGRAM_ENTRY, Some(PATH));
    let x86_program = elf(2, PROGRAM_BASE, PROGRAM_ENTRY, Some(PATH));
    let arm_interpreter = arm_elf(3, INTERP_BASE, INTERP_ENTRY, None);
    let x86_interpreter = elf(3, INTERP_BASE, INTERP_ENTRY, None);
    for (program, machine, interpreter) in [
        (&x86_program, 62, &arm_interpreter),
        (&arm_program, EM_AARCH64, &x86_interpreter),
    ] {
        let headers = read(program, machine).expect("read the executable with PT_INTERP");
        let result = unsafe {
            // The wrong machine must prevent the mapper from being called.
            headers.load_interpreter(
                (),
                PROGRAM_BASE..PROGRAM_BASE + 0x10000,
                true,
                |_, consume| consume(interpreter.len() as u64, &mut |offset, dst| {
                    let offset = offset as usize;
                    dst.copy_from_slice(&interpreter[offset..offset + dst.len()]);
                    Ok(())
                }, None),
                |_, _, _, _, _| panic!("interpreter for the wrong machine reached the mapper"),
            )
        };
        assert!(matches!(result, Err(Errno(ENOEXEC))));
    }
}

#[test]
fn static_auxv_aarch64() {
    let program = arm_elf(2, PROGRAM_BASE, PROGRAM_ENTRY, None);
    let headers = read(&program, EM_AARCH64).unwrap();
    assert_eq!(headers.interpreter_path(), None);
    let plan = headers.exec_plan(None).unwrap();
    assert_eq!(plan.initial_pc(), PROGRAM_ENTRY);
    assert_eq!(
        plan.auxv(RANDOM, EXECFN, IDS).collect::<Vec<_>>(),
        [
            (9, PROGRAM_ENTRY),
            (3, PROGRAM_BASE + 64),
            (5, 1),
            (4, 56),
            (6, PAGE),
            (25, RANDOM),
            (31, EXECFN),
            (11, 1000),
            (12, 1001),
            (13, 2000),
            (14, 2001),
            (23, 1),
            (16, 0),
            (26, 0),
            (51, 5120),
            (0x6000_0002, 1),
            (0, 0),
        ]
    );
}

#[test]
fn pie_handoff_supplies_bias_without_pt_phdr() {
    let program = elf(3, INTERP_BASE, INTERP_ENTRY, Some(PATH));
    let interpreter = read(&elf(3, INTERP_BASE, INTERP_ENTRY, None), 62).unwrap();
    let headers = read(&program, 62).unwrap()
        .position_program(PROGRAM_BASE..PROGRAM_BASE + 0x10000).unwrap();
    let plan = headers.exec_plan(Some((&interpreter, PROGRAM_BASE..PROGRAM_BASE + 0x10000)))
        .unwrap();
    let auxv: std::collections::BTreeMap<_, _> = plan.auxv(RANDOM, EXECFN, IDS).collect();
    let bias = PROGRAM_BASE - INTERP_BASE;
    assert_eq!(auxv[&0x6000_0000], bias);
    assert_eq!(auxv[&3], bias + INTERP_BASE + 64);
    assert_eq!(auxv[&9], bias + INTERP_ENTRY);
    assert_eq!(plan.auxv_size(), auxv.len() * 16);
}

/// A static PIE (ET_DYN without PT_INTERP, `gcc -static-pie`) is placed in the
/// region given for programs, and starts there with no interpreter's base.
#[test]
fn a_static_pie_starts_where_it_is_placed() {
    let region = PROGRAM_BASE..PROGRAM_BASE + 0x10000;
    for (bytes, machine) in [
        (elf(3, INTERP_BASE, INTERP_ENTRY, None), 62),
        (arm_elf(3, INTERP_BASE, INTERP_ENTRY, None), EM_AARCH64),
    ] {
        let headers = read(&bytes, machine).unwrap().position_program(region.clone()).unwrap();
        let plan = headers.exec_plan(None).unwrap();
        let bias = PROGRAM_BASE - INTERP_BASE;
        assert_eq!(plan.initial_pc(), bias + INTERP_ENTRY);
        let auxv: std::collections::BTreeMap<_, _> = plan.auxv(RANDOM, EXECFN, IDS).collect();
        assert_eq!((auxv[&3], auxv[&9]), (bias + INTERP_BASE + 64, bias + INTERP_ENTRY));
        assert_eq!(auxv.get(&7).copied().unwrap_or(0), 0, "AT_BASE names an interpreter");
    }
    // Headers that no PT_LOAD holds are nowhere: AT_PHDR is 0, not the bias.
    let mut bare = elf(3, INTERP_BASE, INTERP_ENTRY, None);
    move_load(&mut bare, 0, 0x300, INTERP_BASE + 0x300, PAGE - 0x300);
    let headers = read(&bare, 62).unwrap().position_program(region.clone()).unwrap();
    let auxv: std::collections::BTreeMap<_, _> =
        headers.exec_plan(None).unwrap().auxv(RANDOM, EXECFN, IDS).collect();
    assert_eq!((auxv[&3], auxv[&9]), (0, PROGRAM_BASE - INTERP_BASE + INTERP_ENTRY));
    // A program linked at an address stays there.
    let headers = read(&elf(2, PROGRAM_BASE, PROGRAM_ENTRY, None), 62).unwrap()
        .position_program(PROGRAM_BASE + 0x8000..PROGRAM_BASE + 0x10000).unwrap();
    assert_eq!(headers.exec_plan(None).unwrap().initial_pc(), PROGRAM_ENTRY);
}

/// `program` with a PT_PHDR first that names the header table at `address`
/// (gABI ch. 5: it precedes each PT_LOAD).
fn with_pt_phdr(mut program: Vec<u8>, address: u64) -> Vec<u8> {
    let count = u16::from_le_bytes(program[56..58].try_into().unwrap());
    let end = 64 + usize::from(count) * 56;
    program.copy_within(64..end, 64 + 56);
    program[64..64 + 56].fill(0);
    put(&mut program, 64, &6u32.to_le_bytes()); // PT_PHDR
    put(&mut program, 64 + 8, &64u64.to_le_bytes());
    put(&mut program, 64 + 16, &address.to_le_bytes());
    put(&mut program, 56, &(count + 1).to_le_bytes());
    program
}

/// Add a PT_LOAD of `filesz` bytes from file offset `offset` at `address`.
fn add_load(program: &mut [u8], offset: u64, address: u64, filesz: u64) {
    let count = u16::from_le_bytes(program[56..58].try_into().unwrap());
    let at = 64 + usize::from(count) * 56;
    put(program, at, &1u32.to_le_bytes());
    put(program, at + 4, &4u32.to_le_bytes()); // PF_R
    for (field, value) in [(8, offset), (16, address), (32, filesz), (40, filesz), (48, PAGE)] {
        put(program, at + field, &value.to_le_bytes());
    }
    put(program, 56, &(count + 1).to_le_bytes());
}

/// Change the file offset, address, and file size of program header `index`.
fn move_load(program: &mut [u8], index: usize, offset: u64, address: u64, filesz: u64) {
    let at = 64 + index * 56;
    for (field, value) in [(8, offset), (16, address), (32, filesz)] {
        put(program, at + field, &value.to_le_bytes());
    }
}

/// AT_PHDR is where a PT_LOAD puts the header table, which PT_PHDR may confirm.
/// A program whose headers are not in memory, or are not where PT_PHDR says,
/// has none (0), and cannot be run by an interpreter (ENOEXEC).
#[test]
fn at_phdr_is_the_mapped_header_table() {
    let mapped = PROGRAM_BASE + 64;
    let elsewhere = PROGRAM_BASE + 0x10_0000;
    for path in [None, Some(PATH)] {
        let program = || elf(2, PROGRAM_BASE, PROGRAM_ENTRY, path);
        let load = usize::from(path.is_some());
        let expect = |bytes: &[u8], address: Option<u64>, what: &str| {
            match (read(bytes, 62), path.is_some(), address) {
                (Err(Errno(errno)), true, None) => assert_eq!(errno, ENOEXEC, "{what}"),
                (Ok(headers), _, Some(address)) => assert_eq!(headers.summary()[1], address, "{what}"),
                (Ok(headers), false, None) => assert_eq!(headers.summary()[1], 0, "{what}"),
                _ => panic!("{what}: wrongly refused or accepted"),
            }
        };
        expect(&program(), Some(mapped), "one PT_LOAD");
        expect(&with_pt_phdr(program(), mapped), Some(mapped), "PT_PHDR agrees");
        expect(&with_pt_phdr(program(), mapped + 8), None, "PT_PHDR names another place");
        expect(&with_pt_phdr(program(), 0), None, "PT_PHDR names address 0");

        // The table is in the second PT_LOAD, away from the lowest address.
        let mut second = program();
        move_load(&mut second, load, 0x300, PROGRAM_ENTRY, 0x100);
        add_load(&mut second, 0, elsewhere, 0x200);
        expect(&second, Some(elsewhere + 64), "the second PT_LOAD holds the table");
        // Twice in memory: the first, unless PT_PHDR names the other.
        let mut twice = program();
        add_load(&mut twice, 0, elsewhere, 0x200);
        expect(&twice, Some(mapped), "two PT_LOADs hold the table");
        expect(&with_pt_phdr(twice, elsewhere + 64), Some(elsewhere + 64), "PT_PHDR names the second");

        // Only part of the table is in the file bytes of a PT_LOAD.
        let end = 64 + 56 * (load as u64 + 1);
        for (offset, filesz, whole) in [(0, end, true), (0, end - 1, false), (64, PAGE - 64, true), (65, PAGE - 65, false)] {
            let mut part = program();
            move_load(&mut part, load, offset, PROGRAM_BASE + offset, filesz);
            expect(&part, whole.then_some(mapped), "the table's ends");
        }
        let mut unmapped = program();
        move_load(&mut unmapped, load, 0x300, PROGRAM_ENTRY, 0x100);
        expect(&unmapped, None, "no PT_LOAD holds the table");
        expect(&with_pt_phdr(unmapped, mapped), None, "PT_PHDR for a table that is not in memory");
    }
    // The largest file values neither wrap nor panic.
    assert!(exec_elf::HeaderTable::new(u64::MAX - 55, 1).is_none());
    let mut high = exec_elf::HeaderTable::new(64, 1).unwrap();
    high.note(1, 0, u64::MAX - 63, PAGE);
    assert_eq!(high.address(u64::MAX), None);
    high.note(1, 1, u64::MAX, u64::MAX);
    assert_eq!(high.address(u64::MAX), None);
    high.note(1, 0, (1 << 47) - 120, PAGE);
    assert_eq!(high.address(1 << 47), Some((1 << 47) - 56), "the table ends where user space does");
    assert_eq!(high.address((1 << 47) - 1), None);
}

#[test]
fn static_auxv() {
    let headers = read(&elf(2, PROGRAM_BASE, PROGRAM_ENTRY, None), 62).unwrap();
    assert_eq!(headers.interpreter_path(), None);
    let plan = headers.exec_plan(None).unwrap();
    assert_eq!(plan.initial_pc(), PROGRAM_ENTRY);
    assert_eq!(
        plan.auxv(RANDOM, EXECFN, IDS).collect::<Vec<_>>(),
        [
            (9, PROGRAM_ENTRY),
            (3, PROGRAM_BASE + 64),
            (5, 1),
            (4, 56),
            (6, PAGE),
            (25, RANDOM),
            (31, EXECFN),
            (11, 1000),
            (12, 1001),
            (13, 2000),
            (14, 2001),
            (23, 1),
            (16, 0),
            (26, 0),
            (51, 2048),
            (0x6000_0002, 1),
            (0, 0),
        ]
    );
}
