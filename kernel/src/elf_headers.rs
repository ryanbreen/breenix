//! The ELF64 file and program header records and their reads from a file's
//! bytes, for the loaders of both architectures. tests/rustiness_regressions_test.py
//! builds this file whole under Miri's alignment check (DEV-359(4)(b)).

use core::mem;

/// ELF file header
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Elf64Header {
    pub magic: [u8; 4],
    pub class: u8,
    pub data: u8,
    pub version: u8,
    pub osabi: u8,
    pub abiversion: u8,
    pub _pad: [u8; 7],
    pub elf_type: u16,
    pub machine: u16,
    pub version2: u32,
    pub entry: u64,
    pub phoff: u64,
    pub shoff: u64,
    pub flags: u32,
    pub ehsize: u16,
    pub phentsize: u16,
    pub phnum: u16,
    pub shentsize: u16,
    pub shnum: u16,
    pub shstrndx: u16,
}

/// Program header
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Elf64ProgramHeader {
    pub p_type: u32,
    pub p_flags: u32,
    pub p_offset: u64,
    pub p_vaddr: u64,
    pub p_paddr: u64,
    pub p_filesz: u64,
    pub p_memsz: u64,
    pub p_align: u64,
}

fn program_header_offset(
    header: &Elf64Header,
    index: usize,
    len: usize,
) -> Result<usize, &'static str> {
    if header.phentsize as usize != mem::size_of::<Elf64ProgramHeader>() {
        return Err("Invalid program header size");
    }
    let start = (header.phoff as usize)
        .checked_add(
            index
                .checked_mul(header.phentsize as usize)
                .ok_or("Program header overflow")?,
        )
        .ok_or("Program header overflow")?;
    if start
        .checked_add(mem::size_of::<Elf64ProgramHeader>())
        .ok_or("Program header overflow")?
        > len
    {
        return Err("Program header out of bounds");
    }
    Ok(start)
}

/// The file header read from the first 64 bytes of `data`, if `data` has them.
pub(super) fn read_header(data: &[u8]) -> Option<Elf64Header> {
    if data.len() < mem::size_of::<Elf64Header>() {
        return None;
    }

    // SAFETY: The length check above covers the header. Its fields are
    // integers, so any bit pattern is a valid value, and read_unaligned
    // accepts a byte slice with alignment 1.
    Some(unsafe { data.as_ptr().cast::<Elf64Header>().read_unaligned() })
}

/// Program header `index` of the file `data`, whose file header is `header`.
pub(super) fn read_program_header(
    data: &[u8],
    header: &Elf64Header,
    index: usize,
) -> Result<Elf64ProgramHeader, &'static str> {
    let ph_start = program_header_offset(header, index, data.len())?;

    // SAFETY: program_header_offset checked the full record. Its fields
    // are integers, and read_unaligned copies out an owned value without
    // borrowing the bytes as a header.
    Ok(unsafe { data[ph_start..].as_ptr().cast::<Elf64ProgramHeader>().read_unaligned() })
}

/// The bytes of `data` that the segment `ph` takes from the file.
pub(super) fn segment_bytes<'a>(data: &'a [u8], ph: &Elf64ProgramHeader) -> Result<&'a [u8], &'static str> {
    if ph.p_filesz > ph.p_memsz {
        return Err("Segment file size exceeds memory size");
    }
    // Without bytes in the file, its offset need not be in the file either.
    if ph.p_filesz == 0 {
        return Ok(&[]);
    }
    let end = ph.p_offset.checked_add(ph.p_filesz).ok_or("Segment file range overflow")?;
    data.get(ph.p_offset as usize..end as usize).ok_or("Segment data out of bounds")
}
