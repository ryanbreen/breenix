//! Shared objects, and the debugging sections of a program: ELF gABI chapters 4, 5, and 8.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use bobj::elf::{aarch64, amd64, Elf, SHF_ALLOC, SHN_UNDEF};

const ET_DYN: u16 = 3;
const LAYOUT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../userspace/programs/linker-hosted.ld"
);

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("bld-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn compile(&self, arch: &str, name: &str, source: &str) {
        fs::write(self.0.join(format!("{name}.c")), source).unwrap();
        let clang = std::env::var_os("CLANG").unwrap_or_else(|| "clang".into());
        let target = format!("--target={arch}-unknown-none-elf");
        let (output, input) = (format!("{name}.o"), format!("{name}.c"));
        self.run(Command::new(clang).args([
            &target,
            "-c",
            "-g",
            "-O1",
            "-fPIC",
            "-ffreestanding",
            "-ffunction-sections",
            "-o",
            &output,
            &input,
        ]));
    }

    fn link(&self, args: &[&str]) {
        self.run(Command::new(env!("CARGO_BIN_EXE_bld")).args(args));
    }

    fn run(&self, command: &mut Command) {
        let output = command.current_dir(&self.0).output().unwrap();
        assert!(
            output.status.success(),
            "{command:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn read(&self, name: &str) -> Vec<u8> {
        fs::read(self.0.join(name)).unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn section(elf: &Elf<'_>, name: &[u8]) -> Option<usize> {
    (1..elf.section_count()).find(|&index| elf.section_name(index).unwrap() == name)
}

/// The names of a symbol table's symbols that are defined, or that are not.
fn names(elf: &Elf<'_>, table: &[u8], defined: bool) -> BTreeSet<String> {
    let symbols = elf.symbols(section(elf, table).unwrap()).unwrap();
    (1..symbols.len())
        .map(|index| symbols.get(index).unwrap())
        .filter(|symbol| (symbol.section != SHN_UNDEF) == defined && !symbol.name.is_empty())
        .map(|symbol| String::from_utf8(symbol.name.to_vec()).unwrap())
        .collect()
}

fn set<const N: usize>(names: [&str; N]) -> BTreeSet<String> {
    names.map(String::from).into()
}

#[test]
fn a_shared_object_exports_its_names_and_imports_the_others() {
    for (arch, relative, absolute) in [
        (
            "aarch64",
            1027, // R_AARCH64_RELATIVE
            aarch64::R_AARCH64_ABS64,
        ),
        ("x86_64", 8, amd64::R_64),
    ] {
        let scratch = Scratch::new(&format!("shared-{arch}"));
        scratch.compile(
            arch,
            "dep",
            "int depvar = 7; int dep(int x) { return x + 1; }",
        );
        scratch.compile(
            arch,
            "one",
            "extern int dep(int), depvar; static int local = 3;
             int *near = &local, *far = &depvar;
             __attribute__((noinline)) int inside(int x) { return dep(x) + *near; }
             int exported(int x) { return inside(x) + *far; }",
        );
        scratch.link(&["-shared", "-soname", "dep.so.1", "-o", "dep.so", "dep.o"]);
        fs::write(
            scratch.0.join("exports"),
            "{ global: exported; local: *; };",
        )
        .unwrap();
        scratch.link(&[
            "-shared",
            "--version-script=exports",
            "-o",
            "one.so",
            "one.o",
            "dep.so",
        ]);

        let bytes = scratch.read("one.so");
        let elf = Elf::parse(&bytes).unwrap();
        assert_eq!(elf.header().file_type, ET_DYN);
        assert_eq!(names(&elf, b".dynsym", true), set(["exported"]));
        assert_eq!(names(&elf, b".dynsym", false), set(["dep", "depvar"]));
        let strings = elf
            .section_data(section(&elf, b".dynstr").unwrap())
            .unwrap()
            .unwrap();
        assert!(
            strings.windows(8).any(|name| name == b"dep.so.1"),
            "{arch}: it needs dep.so.1"
        );

        // The pointer to `local` moves with the object, and holds its address here.
        let relocations = elf
            .relocations(section(&elf, b".rela.dyn").unwrap())
            .unwrap();
        let all: Vec<_> = (0..relocations.len())
            .map(|index| relocations.get(index).unwrap())
            .collect();
        let data = (1..elf.section_count())
            .map(|index| elf.section(index).unwrap())
            .find(|header| {
                all.iter().any(|r| {
                    r.kind == relative && r.offset.wrapping_sub(header.address) < header.size
                })
            })
            .unwrap_or_else(|| panic!("{arch}: no pointer moves with the object"));
        assert!(data.flags & SHF_ALLOC != 0);
        assert!(
            all.iter().any(|r| r.kind == absolute),
            "{arch}: no address of depvar"
        );
    }
}

#[test]
fn a_program_keeps_its_symbols_and_debugging_sections_until_they_are_stripped() {
    for arch in ["aarch64", "x86_64"] {
        let scratch = Scratch::new(&format!("debug-{arch}"));
        scratch.compile(
            arch,
            "one",
            "static __attribute__((noinline)) int inner(int x) { return x * 3; }
             void gone(void) {}
             void _start(void) { static volatile int out; for (;;) out = inner(out); }",
        );
        let link = |extra: &[&str]| {
            let mut args = vec![
                "-flavor",
                "gnu",
                "--gc-sections",
                "-T",
                LAYOUT,
                "-o",
                "one",
                "one.o",
            ];
            args.extend(extra);
            scratch.link(&args);
            scratch.read("one")
        };
        let bytes = link(&[]);
        let elf = Elf::parse(&bytes).unwrap();
        let symbols = names(&elf, b".symtab", true);
        assert!(
            symbols.contains("inner") && symbols.contains("_start"),
            "{arch}: {symbols:?}"
        );
        assert!(
            !symbols.contains("gone"),
            "{arch}: a symbol of code that is not there"
        );
        let debug = section(&elf, b".debug_info").expect("no .debug_info");
        let header = elf.section(debug).unwrap();
        assert_eq!((header.flags & SHF_ALLOC, header.address), (0, 0));
        assert!(section(&elf, b".debug_line").is_some());

        let bytes = link(&["--strip-debug"]);
        let elf = Elf::parse(&bytes).unwrap();
        assert!(
            section(&elf, b".debug_info").is_none(),
            "{arch}: --strip-debug left .debug_info"
        );
        assert!(names(&elf, b".symtab", true).contains("inner"));
    }
}
