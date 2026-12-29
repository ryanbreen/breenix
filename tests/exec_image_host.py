#!/usr/bin/env python3
"""Run production exec-image parsing with explicit filesystem/user-copy shims."""
from pathlib import Path
import os
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
source = (ROOT / "kernel/src/syscall/exec.rs").read_text()
arguments = source[source.index("pub(crate) struct Arguments"):source.index("pub(crate) fn copy_string")]
images = source[source.index("/// Resolve scripts using"):source.index("/// Map enough initial stack")]
harness = r'''
extern crate alloc;
use alloc::vec::Vec;
use core::ops::Range;
const DEFAULT_STACK_LIMIT: u64 = 1024 * 1024;
const ARG_MAX: usize = DEFAULT_STACK_LIMIT as usize / 4;
mod errno {
    pub const E2BIG: i32 = 7;
    pub const EACCES: i32 = 13;
    pub const EFAULT: i32 = 14;
    pub const EISDIR: i32 = 21;
    pub const ELOOP: i32 = 40;
    pub const ENOENT: i32 = 2;
    pub const ENOEXEC: i32 = 8;
    pub const ENOMEM: i32 = 12;
}
use errno::*;
/// The loader's image kinds: the kernel maps an ELF as it reads it, which
/// this harness does not; in-memory images take the same parsing path.
mod exec_elf {
    #[derive(Debug)] pub struct MappedElf<'a>(pub core::marker::PhantomData<&'a ()>);
    pub enum Image { Elf(MappedElf<'static>), Script(Vec<u8>), Bytes(Vec<u8>) }
    #[derive(Debug)] pub enum ProcessImage<'a> { Owned(Vec<u8>), Mapped(MappedElf<'a>) }
}
use exec_elf::{Image, MappedElf, ProcessImage};
mod userptr {
    pub fn copy_from_user<T: Copy>(ptr: *const T) -> Result<T, u64> {
        if ptr.is_null() { return Err(14); }
        Ok(unsafe { ptr.read_unaligned() })
    }
    pub fn read_user_bytes(dst: *mut u8, src: u64, len: usize) -> Result<(), u64> {
        if src == 0 { return Err(14); }
        unsafe { core::ptr::copy_nonoverlapping(src as *const u8, dst, len); }
        Ok(())
    }
}
mod process { pub mod limits {
    pub const STACK: usize = 3;
    thread_local! { pub static SOFT: core::cell::Cell<u64> = const { core::cell::Cell::new(crate::DEFAULT_STACK_LIMIT) }; }
    pub fn callers(which: usize) -> u64 { assert_eq!(which, STACK); SOFT.get() }
} }
mod memory { pub mod layout { pub const USER_STACK_REGION_END: u64 = 0x800000000000; } }
fn elf() -> Vec<u8> {
    let mut b = vec![0; 120];
    b[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    b[16..18].copy_from_slice(&2u16.to_le_bytes());
    b[18..20].copy_from_slice(&183u16.to_le_bytes());
    b[52..54].copy_from_slice(&64u16.to_le_bytes());
    b[54..56].copy_from_slice(&56u16.to_le_bytes());
    b[56..58].copy_from_slice(&1u16.to_le_bytes());
    b[32..40].copy_from_slice(&64u64.to_le_bytes());
    b[24..32].copy_from_slice(&0x10000u64.to_le_bytes());
    b[64..68].copy_from_slice(&1u32.to_le_bytes());
    b[68..72].copy_from_slice(&1u32.to_le_bytes());
    b[80..88].copy_from_slice(&0x10000u64.to_le_bytes());
    b[96..104].copy_from_slice(&120u64.to_le_bytes());
    b[104..112].copy_from_slice(&120u64.to_le_bytes());
    b
}
#[test]
fn a_pathname_is_read_as_it_was_given() {
    let arg = b"argument\0";
    let vector = [arg.as_ptr() as u64, 0];
    let copied = Arguments::copy_from_user(b"/bin/child", vector.as_ptr() as u64, 0).unwrap();
    assert_eq!(copied.slices().unwrap().0, [arg.as_slice()]);
    for (input, expected) in [(b"./child".as_slice(), b"./child".as_slice()),
                              (b"tools/child".as_slice(), b"tools/child".as_slice()),
                              (b"child".as_slice(), b"child".as_slice())] {
        let mut args = Arguments::copy_from_user(input, 0, 0).unwrap();
        let (image, ()) = read_image(input, &mut args, |path| {
            assert_eq!(path, expected);
            Ok((Image::Bytes(elf()), ()))
        }).unwrap();
        assert!(matches!(image, ProcessImage::Owned(data) if data == elf()));
    }
}
/// Linux names a script to its interpreter as execve(2) was given it, and an
/// interpreter line may be relative too.
#[test]
fn a_script_keeps_the_name_that_it_was_started_by() {
    for (input, line, interpreter, expected) in [
        (b"./s.sh".as_slice(), b"#!/bin/sh\n".as_slice(), b"/bin/sh".as_slice(), [b"/bin/sh\0".as_slice(), b"./s.sh\0"]),
        (b".//s.sh", b"#!./interp\n", b"./interp", [b"./interp\0", b".//s.sh\0"]),
        (b"../d/s.sh", b"#!/bin/sh\n", b"/bin/sh", [b"/bin/sh\0", b"../d/s.sh\0"]),
    ] {
        let mut args = Arguments::copy_from_user(input, 0, 0).unwrap();
        let mut seen = Vec::new();
        read_image(input, &mut args, |path| {
            seen.push(path.to_vec());
            Ok((Image::Bytes(if seen.len() == 1 { line.to_vec() } else { elf() }), ()))
        }).unwrap();
        assert_eq!(seen, [input, interpreter]);
        assert_eq!(args.slices().unwrap().0, expected);
    }
}
#[test]
fn a_bare_name_is_a_file_of_the_working_directory_alone() {
    let mut args = Arguments::copy_from_user(b"child", 0, 0).unwrap();
    let mut seen = Vec::new();
    read_image(b"child", &mut args, |path| {
        seen.push(path.to_vec());
        Err::<(Image, ()), _>(2)
    }).unwrap_err();
    assert_eq!(seen, [b"child"]);
}
#[test]
fn spawn_keeps_every_argument_past_sixty_four() {
    let strings: Vec<Vec<u8>> = (0..300).map(|i| format!("argument-{i}\0").into_bytes()).collect();
    let mut vector: Vec<u64> = strings.iter().map(|s| s.as_ptr() as u64).collect();
    vector.push(0);
    let args = Arguments::for_spawn(b"/bin/child", vector.as_ptr() as u64, 0).unwrap();
    assert_eq!(args.slices().unwrap().0, strings.iter().map(Vec::as_slice).collect::<Vec<_>>());
}
#[test]
fn spawn_names_the_program_when_the_list_is_absent_or_empty() {
    let empty = [0u64];
    let home = b"HOME=/home/ud\0";
    let environment = [home.as_ptr() as u64, 0];
    for vector in [0, empty.as_ptr() as u64] {
        let args = Arguments::for_spawn(b"/bin/child", vector, environment.as_ptr() as u64).unwrap();
        assert_eq!(args.slices().unwrap(), (vec![b"/bin/child\0".as_slice()], vec![home.as_slice()]));
    }
}
#[test]
fn spawn_refuses_a_list_over_arg_max() {
    // execve(2): the strings and their pointers count against ARG_MAX.
    let string = [b'a'; 4095].iter().copied().chain([0]).collect::<Vec<u8>>();
    let fits = ARG_MAX / (string.len() + 8);
    let mut vector = vec![string.as_ptr() as u64; fits];
    vector.push(0);
    assert_eq!(Arguments::for_spawn(b"/bin/child", vector.as_ptr() as u64, 0).unwrap().slices().unwrap().0.len(), fits);
    vector.insert(0, string.as_ptr() as u64);
    assert_eq!(Arguments::for_spawn(b"/bin/child", vector.as_ptr() as u64, 0).err(), Some(E2BIG as u64));
}
/// execve(2): a quarter of the caller's soft limit of the stack, and 32 pages at least. More
/// than ARG_MAX no limit gives.
#[test]
fn the_limit_of_the_stack_bounds_the_arguments() {
    let string = [b'a'; 4095].iter().copied().chain([0]).collect::<Vec<u8>>();
    for (soft, limit) in [(800 * 1024, 200 * 1024), (64 * 1024, 32 * 4096), (0, 32 * 4096), (u64::MAX, ARG_MAX)] {
        process::limits::SOFT.set(soft);
        let fits = limit / (string.len() + 8);
        let mut vector = vec![string.as_ptr() as u64; fits];
        vector.push(0);
        let list = |vector: &Vec<u64>| Arguments::copy_from_user(b"/bin/child", vector.as_ptr() as u64, 0);
        let mut args = list(&vector).unwrap();
        // The line of a script adds its interpreter under the same limit.
        let long = vec![b'i'; limit - (fits - 1) * (string.len() + 8)];
        assert_eq!(args.interpreter(&long, b"", b"/s").err(), Some(E2BIG as u64), "{soft}");
        vector.insert(0, string.as_ptr() as u64);
        assert_eq!(list(&vector).err(), Some(E2BIG as u64), "{soft}");
    }
}
#[test]
fn mapped_elf_is_returned_without_another_read() {
    let mut args = Arguments::copy_from_user(b"/bin/child", 0, 0).unwrap();
    let mut reads = 0;
    let (image, ()) = read_image(b"/bin/child", &mut args, |_| {
        reads += 1;
        Ok((Image::Elf(MappedElf(core::marker::PhantomData)), ()))
    }).unwrap();
    assert!(matches!(image, ProcessImage::Mapped(_)));
    assert_eq!(reads, 1);
}
#[test]
fn non_utf8_image_and_script_arguments_are_preserved() {
    let input = b"/tmp/child\xff";
    let mut args = Arguments::copy_from_user(input, 0, 0).unwrap();
    let mut reads = 0;
    read_image(input, &mut args, |path| {
        reads += 1;
        if reads == 1 {
            assert_eq!(path, input);
            Ok((Image::Bytes(b"#!/bin/interpreter --flag\xfe\n".to_vec()), ()))
        } else {
            assert_eq!(path, b"/bin/interpreter");
            Ok((Image::Bytes(elf()), ()))
        }
    }).unwrap();
    assert_eq!(reads, 2);
    let (argv, envp) = args.slices().unwrap();
    assert_eq!(argv, [b"/bin/interpreter\0".as_slice(), b"--flag\xfe\0".as_slice(), b"/tmp/child\xff\0".as_slice()]);
    assert!(envp.is_empty());
}
#[test]
fn filesystem_script_line_gives_the_same_arguments() {
    let input = b"/tmp/child\xff";
    let mut args = Arguments::copy_from_user(input, 0, 0).unwrap();
    let mut reads = 0;
    read_image(input, &mut args, |path| {
        reads += 1;
        if reads == 1 {
            Ok((Image::Script(b"/bin/interpreter --flag\xfe".to_vec()), ()))
        } else {
            assert_eq!(path, b"/bin/interpreter");
            Ok((Image::Bytes(elf()), ()))
        }
    }).unwrap();
    let (argv, _) = args.slices().unwrap();
    assert_eq!(argv, [b"/bin/interpreter\0".as_slice(), b"--flag\xfe\0".as_slice(), b"/tmp/child\xff\0".as_slice()]);
}
#[test]
fn missing_non_utf8_file_preserves_enoent() {
    let mut args = Arguments::copy_from_user(b"/tmp/missing\xff", 0, 0).unwrap();
    assert_eq!(read_image(b"/tmp/missing\xff", &mut args, |_| Err::<(Image, ()), _>(2)).unwrap_err(), 2);
}
#[test]
fn interpreter_cycle_and_invalid_elf_are_rejected() {
    let mut args = Arguments::copy_from_user(b"/loop", 0, 0).unwrap();
    assert_eq!(read_image(b"/loop", &mut args, |_| Ok((Image::Bytes(b"#!/loop\n".to_vec()), ()))).unwrap_err(), 40);
    assert_eq!(read_image(b"/bad", &mut args, |_| Ok((Image::Bytes(vec![0; 64]), ()))).unwrap_err(), 8);
}
'''
# Both spawn handlers read their list through `Arguments`, and both builders
# size the child's stack from it, so neither can keep a limit of its own.
for name, start, end in [
    ("kernel/src/syscall/handlers.rs", "pub fn sys_spawn(", "pub fn sys_exit_group("),
    ("kernel/src/arch_impl/aarch64/syscall_entry.rs", "fn sys_spawn_aarch64(", "#[cfg(test)]"),
]:
    handler = (ROOT / name).read_text()
    handler = handler[handler.index(start):]
    handler = handler[:handler.index(end)]
    assert "Arguments::for_spawn(" in handler, f"{name}: spawn does not load its list through Arguments"
    assert "MAX_ARGS" not in handler, f"{name}: spawn has its own argument limit"
builders = (ROOT / "kernel/src/process/manager.rs").read_text().split("    fn build_process_with_argv_at(")[1:]
assert len(builders) == 2
for builder in builders:
    builder = builder[:builder.index("Self::finish_build(")]
    assert "exec::stack_size(path, argv, envp)?" in builder, "a spawned child's stack ignores its arguments"
# The production module's super is the harness root in this isolated compilation.
production = (arguments + images).replace("super::", "")
staging = f'#[allow(dead_code)] #[path = "{ROOT / "kernel/src/syscall/staging.rs"}"] mod staging;'
with tempfile.TemporaryDirectory(prefix="breenix-exec-image-") as tmp:
    test = Path(tmp) / "tests.rs"
    test.write_text(harness + staging + production)
    binary = Path(tmp) / "tests"
    env = dict(os.environ, CARGO_BUILD_JOBS="6")
    subprocess.run(["rustc", "--edition=2021", "--test", str(test), "-o", str(binary)], cwd=ROOT, env=env, check=True)
    subprocess.run([str(binary)], check=True)
