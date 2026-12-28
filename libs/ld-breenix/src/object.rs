#[cfg(test)]
mod review_checks;
#[cfg(test)]
mod l1_checks;
#[cfg(test)]
mod r1_checks;

use core::ops::Range;

use crate::elf::{Bytes, Image, Machine, PF_R, PF_W, PF_X, PT_DYNAMIC, PT_GNU_RELRO, PT_TLS};
use crate::symbol_hash::{scan_name, SymbolHash, SymbolName};
#[cfg(feature = "interpreter")]
use crate::tls_module::LATE_MODULE_SHIFT;
use crate::tls_module::TlsModule;
use crate::tls_variant_i::StaticTls;
use crate::work::count;
use crate::{Error, ErrorKind};

#[cfg(test)]
std::thread_local! {
    /// RELA and PLT records the generic relocation loop has decoded.
    pub(crate) static GENERIC_RECORDS: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
}

const DT_NEEDED: u64 = 1;
const DT_PLTRELSZ: u64 = 2;

const DT_SONAME: u64 = 14;
const DT_HASH: u64 = 4;
const DT_STRTAB: u64 = 5;
const DT_SYMTAB: u64 = 6;
const DT_RELA: u64 = 7;
const DT_RELASZ: u64 = 8;
const DT_RELAENT: u64 = 9;
const DT_STRSZ: u64 = 10;
const DT_SYMENT: u64 = 11;
const DT_INIT: u64 = 12;
const DT_FINI: u64 = 13;
const DT_RPATH: u64 = 15;
const DT_SYMBOLIC: u64 = 16;
const DT_REL: u64 = 17;
const DT_PLTREL: u64 = 20;
const DT_TEXTREL: u64 = 22;
const DT_JMPREL: u64 = 23;
const DT_INIT_ARRAY: u64 = 25;
const DT_FINI_ARRAY: u64 = 26;
const DT_INIT_ARRAYSZ: u64 = 27;
const DT_FINI_ARRAYSZ: u64 = 28;
const DT_RUNPATH: u64 = 29;
const DT_FLAGS: u64 = 30;
const DT_PREINIT_ARRAY: u64 = 32;
const DT_PREINIT_ARRAYSZ: u64 = 33;
const DT_RELR: u64 = 36;
const DT_GNU_HASH: u64 = 0x6fff_fef5;
const DT_VERSYM: u64 = 0x6fff_fff0;
// Solaris Linker and Libraries Guide, "Dynamic Section": the link editor
// placed this many RELATIVE records first in the RELA table.
const DT_RELACOUNT: u64 = 0x6fff_fff9;
const DYN_SIZE: u64 = 16;
const SYMBOL_SIZE: u64 = 24;
const RELA_SIZE: u64 = 24;

const SHN_UNDEF: u16 = 0;
const SHN_ABS: u16 = 0xfff1;
const STB_LOCAL: u8 = 0;
const STB_GLOBAL: u8 = 1;
const STB_WEAK: u8 = 2;
const STV_DEFAULT: u8 = 0;
const STV_PROTECTED: u8 = 3;
const STT_TLS: u8 = 6;

const R_X86_64_64: u32 = 1;
const R_X86_64_GLOB_DAT: u32 = 6;
const R_X86_64_JUMP_SLOT: u32 = 7;
const R_X86_64_RELATIVE: u32 = 8;
const R_X86_64_DTPMOD64: u32 = 16;

// AAELF64 2025Q1 §5.7.15, limited to the kinds reported by ARM X2.
const R_AARCH64_ABS64: u32 = 257;
const R_AARCH64_GLOB_DAT: u32 = 1025;
const R_AARCH64_JUMP_SLOT: u32 = 1026;
const R_AARCH64_RELATIVE: u32 = 1027;
const R_AARCH64_TLSDESC: u32 = 1031;

// AAELF64 §5.7.11: the resolver replaces x0 with the TP-relative offset,
// leaving the remaining register state intact. The caller adds TPIDR_EL0.
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn tlsdesc_resolver(_descriptor: *const u64) -> u64 {
    core::arch::naked_asm!("ldr x0, [x0, #8]", "ret");
}

#[cfg(not(target_arch = "aarch64"))]
unsafe extern "C" fn tlsdesc_resolver(descriptor: *const u64) -> u64 {
    // SAFETY: the caller supplies the two live descriptor words.
    unsafe { descriptor.add(1).read() }
}

/// What an AArch64 TLS descriptor holds for offset 0 of an object's thread-local
/// data: the resolver, and the word to which a variable's offset is added.
pub(crate) type TlsBase = [u64; 2];

/// The base of the object in slot `index`, an object of the initial load set.
/// `objects` begins with that set, in load order.
pub(crate) fn static_tls<'a>(
    objects: impl Iterator<Item = Object<'a>>,
    index: usize,
) -> Option<TlsBase> {
    let mut layout = StaticTls::new();
    let mut base = None;
    for object in objects.take(index + 1) {
        base = match object.tls {
            Some(template) => Some(layout.push(template)?),
            None => None,
        };
    }
    Some([tlsdesc_resolver as *const () as u64, base? as u64])
}

/// The base of module `module`, which dlopen added. `resolver` is libc's
/// `__breenix_libc_tlsdesc`.
#[cfg(feature = "interpreter")]
pub(crate) fn late_tls(resolver: u64, module: usize) -> TlsBase {
    [resolver, (module as u64 - 1) << LATE_MODULE_SHIFT]
}

#[derive(Debug, Clone, Copy)]
pub struct Object<'a> {
    image: Image<'a>,
    dynamic: Bytes<'a>,
    strings: Bytes<'a>,
    symbols: Bytes<'a>,
    hash: SymbolHash<'a>,
    symbol_count: u64,
    rela: Option<Bytes<'a>>,
    /// DT_RELACOUNT, or 0. A hint: each counted record is still checked.
    relative_count: u64,
    plt: Option<Bytes<'a>>,
    #[cfg(feature = "interpreter")]
    soname: Option<LinkString<'a>>,
    #[cfg(feature = "interpreter")]
    interpreter_name: Option<&'a core::ffi::CStr>,
    pub(crate) runpath: Option<LinkString<'a>>,
    pub(crate) preinit: Option<Span>,
    pub(crate) init: Option<Span>,
    relro: Option<Span>,
    tls: Option<TlsModule>,
}

/// An eight-byte little-endian store to a validated writable load span.
#[derive(Debug, PartialEq, Eq)]
pub struct Patch {
    pub address: u64,
    pub value: u64,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LinkString<'a> {
    pub bytes: &'a [u8],
    pub offset: u64,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Span {
    start: u64,
    size: u64,
}

impl Span {
    pub fn range(self) -> Range<u64> {
        self.start..self.start + self.size
    }
}

#[derive(Clone, Copy)]
struct Entry {
    value: u64,
    offset: u64,
}

struct Tags<'a> {
    entries: [Option<Entry>; DT_RELR as usize + 1],
    gnu_hash: Option<Entry>,
    relative_count: u64,
    dynamic: Bytes<'a>,
}

impl<'a> Tags<'a> {
    fn parse(dynamic: Bytes<'a>) -> Result<Self, Error<'a>> {
        if dynamic.data.len() as u64 % DYN_SIZE != 0 {
            return Err(dynamic.error(ErrorKind::InvalidDynamic));
        }
        let mut entries = [None; DT_RELR as usize + 1];
        let mut gnu_hash = None;
        let mut relative_count = 0;
        for offset in (0..dynamic.data.len() as u64).step_by(DYN_SIZE as usize) {
            let kind = dynamic.u64(offset)?;
            let entry = Entry {
                value: dynamic.u64(offset + 8)?,
                offset: dynamic.offset + offset,
            };
            if kind == 0 {
                return Ok(Self {
                    entries,
                    gnu_hash,
                    relative_count,
                    dynamic: dynamic.slice(0, offset)?,
                });
            }
            // These tags require semantics outside the KD u3 input profile.
            if matches!(
                kind,
                DT_REL | DT_RELR | DT_VERSYM | DT_SYMBOLIC | DT_TEXTREL | DT_INIT
            ) || (kind == DT_FLAGS && entry.value & 6 != 0)
            {
                return Err(Error {
                    offset: entry.offset,
                    ..dynamic.error(ErrorKind::UnsupportedDynamic(kind))
                });
            }
            let duplicate = if kind == DT_GNU_HASH {
                gnu_hash.replace(entry).is_some()
            } else if kind == DT_RELACOUNT {
                // Only a hint, so a repeated tag stays accepted as before.
                relative_count = entry.value;
                false
            } else if matches!(
                kind,
                DT_PLTRELSZ
                    | DT_SONAME
                    | DT_HASH
                    | DT_STRTAB
                    | DT_SYMTAB
                    | DT_RELA
                    | DT_RELASZ
                    | DT_RELAENT
                    | DT_STRSZ
                    | DT_SYMENT
                    | DT_RPATH
                    | DT_PLTREL
                    | DT_JMPREL
                    | DT_INIT_ARRAY
                    | DT_INIT_ARRAYSZ
                    | DT_FINI
                    | DT_FINI_ARRAY
                    | DT_FINI_ARRAYSZ
                    | DT_RUNPATH
                    | DT_FLAGS
                    | DT_PREINIT_ARRAY
                    | DT_PREINIT_ARRAYSZ
            ) {
                entries[kind as usize].replace(entry).is_some()
            } else {
                false
            };
            if duplicate {
                return Err(Error {
                    offset: entry.offset,
                    ..dynamic.error(ErrorKind::InvalidDynamic)
                });
            }
        }
        Err(dynamic.error(ErrorKind::InvalidDynamic))
    }

    fn get(&self, kind: u64) -> Option<Entry> {
        self.entries[kind as usize]
    }

    fn require(&self, kind: u64) -> Result<Entry, Error<'a>> {
        self.get(kind)
            .ok_or_else(|| self.dynamic.error(ErrorKind::InvalidDynamic))
    }

    fn expect_value(&self, kind: u64, value: u64) -> Result<(), Error<'a>> {
        let entry = self.require(kind)?;
        if entry.value == value {
            return Ok(());
        }
        Err(Error {
            offset: entry.offset,
            ..self.dynamic.error(ErrorKind::InvalidDynamic)
        })
    }

    fn pair(&self, address: u64, size: u64, unit: u64) -> Result<Option<(Entry, u64)>, Error<'a>> {
        match (self.get(address), self.get(size)) {
            (None, None) => Ok(None),
            (Some(address), Some(size)) if size.value % unit == 0 => {
                Ok(Some((address, size.value)))
            }
            (Some(entry), _) | (_, Some(entry)) => Err(Error {
                offset: entry.offset,
                ..self.dynamic.error(ErrorKind::InvalidDynamic)
            }),
        }
    }

    fn array(&self, image: Image<'a>, address: u64, size: u64) -> Result<Option<Span>, Error<'a>> {
        let Some((address, size)) = self.pair(address, size, 8)? else {
            return Ok(None);
        };
        if size == 0 {
            return Ok(None);
        }
        let start = image.address(address.value, size, PF_R, address.offset)?;
        Ok(Some(Span { start, size }))
    }
}

#[derive(Clone, Copy)]
struct Symbol<'a> {
    name: &'a [u8],
    offset: u64,
    binding: u8,
    visibility: u8,
    kind: u8,
    section: u16,
    value: u64,
}

impl<'a> Object<'a> {
    /// Read an ELF64 file through its program headers. `name` is the
    /// caller's canonical absolute pathname for dependency search and errors.
    pub fn parse(name: &'a [u8], file: &'a [u8], bias: u64) -> Result<Self, Error<'a>> {
        Self::from_image(Image::parse(
            Bytes {
                name,
                data: file,
                offset: 0,
            },
            bias,
        )?)
    }

    /// Parse the initial executable from the kernel's mapped program headers
    /// and PT_LOAD bytes. `snapshot` retains immutable copies of the metadata.
    ///
    /// # Safety
    /// The readable, file-backed PT_LOADs in `headers` must be mapped at their
    /// biased addresses and remain readable while this function runs.
    pub unsafe fn from_mapped(
        name: &'a [u8], headers: &[u8], bias: u64, entry: u64, snapshot: crate::elf::Snapshot,
    ) -> Result<Self, Error<'a>> {
        // SAFETY: the caller provides the intact mapped PT_LOADs.
        Self::from_image(unsafe { Image::from_mapped(name, headers, bias, entry, snapshot)? })
    }

    pub(crate) fn from_image(image: Image<'a>) -> Result<Self, Error<'a>> {
        let mut dynamic = None;
        let mut relro = None;
        let mut tls = None;
        for segment in image.segments() {
            let segment = segment?;
            match segment.kind {
                PT_TLS => {
                    let error = || image.at(segment.header_offset, ErrorKind::InvalidProgramHeader);
                    let align = segment.align.max(1);
                    if tls.is_some()
                        || segment.file_size > segment.mem_size
                        || !align.is_power_of_two()
                        || segment.address % align != segment.offset % align
                    {
                        return Err(error());
                    }
                    let mut template = TlsModule {
                        image: core::ptr::null(),
                        file_size: segment.file_size.try_into().map_err(|_| error())?,
                        mem_size: segment.mem_size.try_into().map_err(|_| error())?,
                        align: align.try_into().map_err(|_| error())?,
                    };
                    if template.file_size != 0 {
                        let offset = image.file_offset(
                            segment.address,
                            segment.file_size,
                            segment.header_offset,
                        )?;
                        if offset != segment.offset {
                            return Err(error());
                        }
                        // file_offset validated the range in a readable PT_LOAD.
                        template.image = (image.bias + segment.address) as *const u8;
                    }
                    tls = Some(template);
                }
                PT_DYNAMIC => {
                    let bytes =
                        image.file_at(segment.address, segment.file_size, segment.header_offset)?;
                    if bytes.offset != segment.offset
                        || segment.file_size > segment.mem_size
                        || dynamic.replace(bytes).is_some()
                    {
                        return Err(
                            image.at(segment.header_offset, ErrorKind::InvalidProgramHeader)
                        );
                    }
                }
                PT_GNU_RELRO if segment.mem_size != 0 => {
                    let start = image.address(
                        segment.address,
                        segment.mem_size,
                        PF_W,
                        segment.header_offset,
                    )?;
                    if relro
                        .replace(Span {
                            start,
                            size: segment.mem_size,
                        })
                        .is_some()
                    {
                        return Err(
                            image.at(segment.header_offset, ErrorKind::InvalidProgramHeader)
                        );
                    }
                }
                _ => {}
            }
        }
        let dynamic = dynamic.ok_or_else(|| image.at(0, ErrorKind::MissingDynamic))?;
        let tags = Tags::parse(dynamic)?;
        let runpath = tags.get(DT_RUNPATH);
        if let Some(rpath) = tags.get(DT_RPATH).filter(|_| runpath.is_none()) {
            return Err(image.at(rpath.offset, ErrorKind::UnsupportedDynamic(DT_RPATH)));
        }
        let strtab = tags.require(DT_STRTAB)?;
        let strings = image.file_at(strtab.value, tags.require(DT_STRSZ)?.value, strtab.offset)?;
        let runpath = runpath.map(|entry| string(strings, entry)).transpose()?;
        #[cfg(feature = "interpreter")]
        let soname = tags
            .get(DT_SONAME)
            .map(|entry| string(strings, entry))
            .transpose()?;

        let sysv = tags
            .get(DT_HASH)
            .map(|tag| {
                let header = image.file_at(tag.value, 8, tag.offset)?;
                Ok((tag, header, SymbolHash::sysv_count(header)?))
            })
            .transpose()?;
        let (hash, symbol_count) = if let Some(tag) = tags.gnu_hash {
            SymbolHash::gnu(image, tag.value, tag.offset, sysv.map(|(_, _, count)| count))?
        } else if let Some((tag, header, count)) = sysv {
            (SymbolHash::sysv(image, tag.value, tag.offset, header, count)?, count)
        } else {
            return Err(dynamic.error(ErrorKind::InvalidDynamic));
        };
        tags.expect_value(DT_SYMENT, SYMBOL_SIZE)?;
        let symtab = tags.require(DT_SYMTAB)?;
        let size = SYMBOL_SIZE
            .checked_mul(symbol_count)
            .ok_or_else(|| image.at(symtab.offset, ErrorKind::InvalidHash))?;
        let symbols = image.file_at(symtab.value, size, symtab.offset)?;

        let rela = if let Some((entry, size)) = tags.pair(DT_RELA, DT_RELASZ, RELA_SIZE)? {
            tags.expect_value(DT_RELAENT, RELA_SIZE)?;
            Some(image.file_at(entry.value, size, entry.offset)?)
        } else {
            None
        };
        let plt = if let Some((entry, size)) = tags.pair(DT_JMPREL, DT_PLTRELSZ, RELA_SIZE)? {
            tags.expect_value(DT_PLTREL, DT_RELA)?;
            Some(image.file_at(entry.value, size, entry.offset)?)
        } else {
            None
        };
        // `finalizers` reads these again, so that an object stays small.
        tags.array(image, DT_FINI_ARRAY, DT_FINI_ARRAYSZ)?;
        if let Some(entry) = tags.get(DT_FINI) {
            image.address(entry.value, 1, PF_X, entry.offset)?;
        }
        Ok(Self {
            image,
            dynamic: tags.dynamic,
            strings,
            symbols,
            hash,
            symbol_count,
            rela,
            relative_count: tags.relative_count,
            plt,
            #[cfg(feature = "interpreter")]
            soname,
            #[cfg(feature = "interpreter")]
            interpreter_name: image.interpreter_name(),
            runpath,
            preinit: tags.array(image, DT_PREINIT_ARRAY, DT_PREINIT_ARRAYSZ)?,
            init: tags.array(image, DT_INIT_ARRAY, DT_INIT_ARRAYSZ)?,
            relro,
            tls,
        })
    }

    /// TLS template metadata in the mapped image, if the object has PT_TLS.
    pub fn tls_module(self) -> Option<TlsModule> {
        self.tls
    }

    pub fn name(self) -> &'a [u8] {
        self.image.file.name
    }

    pub fn bias(self) -> u64 {
        self.image.bias
    }

    pub fn relro(self) -> Option<Range<u64>> {
        self.relro.map(Span::range)
    }

    /// Runtime addresses of the FINI_ARRAY's relocated slots, which run from
    /// the last to the first, and of the DT_FINI function, which runs next.
    pub fn finalizers(self) -> (Option<Range<u64>>, Option<u64>) {
        let value = |kind| {
            (0..self.dynamic.data.len() as u64)
                .step_by(DYN_SIZE as usize)
                .find(|&offset| self.dynamic.u64(offset).ok() == Some(kind))
                .and_then(|offset| self.dynamic.u64(offset + 8).ok())
        };
        // Parsing checked that these are in the image and do not overflow.
        let address = |kind| value(kind).map(|address| self.bias() + address);
        (
            address(DT_FINI_ARRAY)
                .zip(value(DT_FINI_ARRAYSZ))
                .map(|(start, size)| start..start + size),
            address(DT_FINI),
        )
    }

    pub(crate) fn is_shared(self) -> bool {
        self.image.shared
    }

    pub(crate) fn at(self, offset: u64, kind: ErrorKind) -> Error<'a> {
        self.image.at(offset, kind)
    }

    pub(crate) fn needed(self) -> impl Iterator<Item = Result<LinkString<'a>, Error<'a>>> {
        (0..self.dynamic.data.len() as u64)
            .step_by(DYN_SIZE as usize)
            .filter_map(move |offset| match self.dynamic.u64(offset) {
                Ok(DT_NEEDED) => Some(self.dynamic.u64(offset + 8).and_then(|value| {
                    string(
                        self.strings,
                        Entry {
                            value,
                            offset: self.dynamic.offset + offset,
                        },
                    )
                })),
                Ok(_) => None,
                Err(error) => Some(Err(error)),
            })
    }

    fn symbol(self, index: u64) -> Result<Symbol<'a>, Error<'a>> {
        let (mut symbol, name) = self.symbol_fields(index)?;
        symbol.name = string(self.strings, name)?.bytes;
        Ok(symbol)
    }

    /// `symbol`, also giving the name's GNU hash from the same pass over it.
    fn symbol_hashed(self, index: u64) -> Result<(Symbol<'a>, u32), Error<'a>> {
        let (mut symbol, name) = self.symbol_fields(index)?;
        let (bytes, hash) = usize::try_from(name.value)
            .ok()
            .and_then(|start| self.strings.data.get(start..))
            .and_then(|tail| {
                let (length, hash) = scan_name(tail)?;
                Some((&tail[..length], hash))
            })
            .ok_or_else(|| Error {
                offset: name.offset,
                ..self.strings.error(ErrorKind::InvalidString)
            })?;
        count!(nul_scans += 1, nul_scan_bytes += bytes.len() + 1);
        symbol.name = bytes;
        Ok((symbol, hash))
    }

    /// A symbol table entry with an empty name, and its st_name.
    fn symbol_fields(self, index: u64) -> Result<(Symbol<'a>, Entry), Error<'a>> {
        let bytes = self.symbols.slice(index * SYMBOL_SIZE, SYMBOL_SIZE)?;
        let name = Entry {
            offset: bytes.offset,
            value: u64::from(bytes.u32(0)?),
        };
        let info = bytes.u16(4)?;
        Ok((
            Symbol {
                name: b"",
                offset: bytes.offset,
                binding: (info as u8) >> 4,
                visibility: ((info >> 8) as u8) & 3,
                kind: (info as u8) & 15,
                section: bytes.u16(6)?,
                value: bytes.u64(8)?,
            },
            name,
        ))
    }

    fn symbol_address(&self, symbol: Symbol<'a>) -> Result<u64, Error<'a>> {
        // TLS offsets and indirect functions require other handling.
        if !matches!(symbol.kind, 0..=3) {
            return Err(self.at(symbol.offset, ErrorKind::InvalidSymbol));
        }
        match symbol.section {
            SHN_ABS => Ok(symbol.value),
            1..=0xfeff => self
                .bias()
                .checked_add(symbol.value)
                .ok_or_else(|| self.at(symbol.offset, ErrorKind::InvalidSymbol)),
            _ => Err(self.at(symbol.offset, ErrorKind::InvalidSymbol)),
        }
    }

    /// Find an externally visible definition using this object's preferred hash table.
    pub fn lookup(self, name: &[u8]) -> Result<Option<u64>, Error<'a>> {
        if name.contains(&0) {
            return Ok(None);
        }
        let query = SymbolName::new(name);
        self.lookup_symbol(&query)?
            .map(|symbol| self.symbol_address(symbol))
            .transpose()
    }

    pub(crate) fn name_hash(&self, query: &SymbolName<'_>) -> u32 {
        self.hash.name_hash(query)
    }

    fn lookup_symbol(&self, query: &SymbolName<'_>) -> Result<Option<Symbol<'a>>, Error<'a>> {
        count!(object_probes += 1);
        self.hash.find(query, self.symbol_count, |index| {
            let bytes = self.symbols.slice(index * SYMBOL_SIZE, SYMBOL_SIZE)?;
            let info = bytes.u16(4)?;
            let binding = (info as u8) >> 4;
            let visibility = ((info >> 8) as u8) & 3;
            let section = bytes.u16(6)?;
            if section == SHN_UNDEF
                || !matches!(binding, STB_GLOBAL | STB_WEAK)
                || !matches!(visibility, STV_DEFAULT | STV_PROTECTED)
            {
                return Ok(None);
            }
            let start = bytes.u32(0)? as usize;
            // The requested name already has a length. Candidate names only
            // need to match that many bytes followed by their NUL terminator.
            let tail = self
                .strings
                .data
                .get(start..)
                .filter(|tail| !tail.is_empty())
                .ok_or_else(|| bytes.error(ErrorKind::InvalidString))?;
            let length = query.bytes.len();
            if tail.get(length) != Some(&0) {
                return Ok(None);
            }
            // A query read from this string table at this offset is these
            // bytes: a requester's own definition needs no compare.
            if tail.as_ptr() != query.bytes.as_ptr() {
                count!(name_compares += 1, name_compare_bytes += length + 1);
                if tail[..length] != *query.bytes {
                    return Ok(None);
                }
            }
            Ok(Some(Symbol {
                name: &tail[..length],
                offset: bytes.offset,
                binding,
                visibility,
                kind: (info as u8) & 15,
                section,
                value: bytes.u64(8)?,
            }))
        })
    }

    /// Search an already ordered scope, stopping at its first definition.
    pub fn lookup_scope(
        objects: impl IntoIterator<Item = Self>,
        name: &[u8],
    ) -> Result<Option<u64>, Error<'a>> {
        if name.contains(&0) {
            return Ok(None);
        }
        Ok(Self::lookup_named_scope(objects, &SymbolName::new(name))?
            .map(|(_, address)| address))
    }

    pub(crate) fn lookup_named_scope(
        objects: impl IntoIterator<Item = Self>,
        query: &SymbolName<'_>,
    ) -> Result<Option<(&'a [u8], u64)>, Error<'a>> {
        for object in objects {
            if let Some(symbol) = object.lookup_symbol(query)? {
                return Ok(Some((symbol.name, object.symbol_address(symbol)?)));
            }
        }
        Ok(None)
    }

    #[cfg(feature = "interpreter")]
    pub(crate) fn interpreter_name(self) -> Option<&'a core::ffi::CStr> {
        self.interpreter_name
    }

    #[cfg(feature = "interpreter")]
    pub(crate) fn matches_name(self, name: &[u8]) -> bool {
        self.name() == name
            || (!name.contains(&b'/')
                && (self.soname.is_some_and(|soname| soname.bytes == name)
                    || self.name().rsplit(|&byte| byte == b'/').next() == Some(name)))
    }

    #[cfg(feature = "interpreter")]
    pub(crate) fn info(self, module: usize) -> Result<crate::dl_abi::ObjectInfo, Error<'a>> {
        use crate::dl_abi::{LoadedObject, ObjectInfo};
        let (phdr, phnum) = self.image.program_headers();
        let dynamic = self
            .image
            .runtime_offset(self.dynamic.offset, DYN_SIZE)
            .ok_or_else(|| self.dynamic.error(ErrorKind::InvalidDynamic))?;
        let text_base = self.image.section_base(b".text").unwrap_or(0);
        let got_base = self.image.section_base(b".got").unwrap_or(0);
        Ok(ObjectInfo {
            object: LoadedObject {
                name: self.name().as_ptr().cast(),
                bias: self.bias(),
                phdr,
                phnum,
                dynamic: dynamic as *const _,
                tls_module_id: module,
            },
            text_base,
            got_base,
        })
    }

    #[cfg(feature = "interpreter")]
    pub(crate) fn address_info(self, address: u64) -> Option<crate::dl_abi::DlInfo> {
        let (base, nearest) = self.nearest_symbol(address)?;
        Some(crate::dl_abi::DlInfo {
            dli_fname: self.name().as_ptr().cast(),
            dli_fbase: base as *mut _,
            dli_sname: nearest.map_or(core::ptr::null(), |(name, _)| name.as_ptr().cast()),
            dli_saddr: nearest.map_or(core::ptr::null_mut(), |(_, value)| value as *mut _),
        })
    }

    /// For a runtime address inside this object's loads: the runtime address
    /// of its first PT_LOAD, and the named, non-absolute dynamic symbol with
    /// the highest address at or below `address` (the last such in table
    /// order when several share it), if any.
    #[cfg(any(test, feature = "interpreter"))]
    pub(crate) fn nearest_symbol(self, address: u64) -> Option<(u64, Option<(&'a [u8], u64)>)> {
        let offset = address.checked_sub(self.bias())?;
        self.image.address(offset, 1, 0, 0).ok()?;
        let base = self
            .image
            .segments()
            .filter_map(Result::ok)
            .find(|segment| segment.kind == crate::elf::PT_LOAD)?
            .address
            + self.bias();
        // Choose from the numeric fields and the name's first byte, keeping
        // the last of equal addresses as max_by_key does, then read only the
        // chosen name. On main a name without a terminator was not a
        // candidate, so if the chosen one lacks it, the full search decides.
        let mut best = None;
        for index in 1..self.symbol_count {
            let Ok((symbol, name)) = self.symbol_fields(index) else {
                continue;
            };
            let named = usize::try_from(name.value)
                .ok()
                .and_then(|start| self.strings.data.get(start))
                .is_some_and(|&first| first != 0);
            let Ok(value) = self.symbol_address(symbol) else {
                continue;
            };
            if named
                && value >= base
                && value <= address
                && symbol.section != SHN_ABS
                && best.is_none_or(|(_, best_value)| value >= best_value)
            {
                best = Some((name, value));
            }
        }
        let Some((name, value)) = best else {
            return Some((base, None));
        };
        if let Ok(name) = string(self.strings, name) {
            return Some((base, Some((name.bytes, value))));
        }
        let nearest = (1..self.symbol_count)
            .filter_map(|index| {
                let symbol = self.symbol(index).ok()?;
                let value = self.symbol_address(symbol).ok()?;
                (value >= base
                    && value <= address
                    && !symbol.name.is_empty()
                    && symbol.section != SHN_ABS)
                    .then_some((symbol.name, value))
            })
            .max_by_key(|&(_, value)| value);
        Some((base, nearest))
    }

    fn resolve(
        &self,
        resolver: &mut Resolver<'_, 'a>,
        index: u64,
        offset: u64,
    ) -> Result<u64, Error<'a>> {
        if index == 0 {
            return Ok(0);
        }
        if index >= self.symbol_count {
            return Err(self.at(offset, ErrorKind::InvalidRelocation));
        }
        // A scope searched by GNU hash first gets the hash from the name's
        // NUL search.
        let (symbol, hash) = if resolver.prefers_gnu() {
            let (symbol, hash) = self.symbol_hashed(index)?;
            (symbol, Some(hash))
        } else {
            (self.symbol(index)?, None)
        };
        if !matches!(symbol.binding, STB_LOCAL | STB_GLOBAL | STB_WEAK)
            || !matches!(symbol.kind, 0..=3)
        {
            return Err(self.at(symbol.offset, ErrorKind::InvalidSymbol));
        }
        if symbol.binding == STB_LOCAL || symbol.visibility != STV_DEFAULT {
            if symbol.section != SHN_UNDEF {
                return self.symbol_address(symbol);
            }
        } else if let Some((slot, definition)) = resolver.lookup_hashed(symbol.name, hash)? {
            resolver.bound |= 1u128.checked_shl(slot as u32).unwrap_or(0);
            return resolver.objects[slot].symbol_address(definition);
        }
        if symbol.section == SHN_UNDEF && symbol.binding == STB_WEAK {
            return Ok(0);
        }
        Err(Error {
            detail: symbol.name,
            ..self.at(offset, ErrorKind::UndefinedSymbol)
        })
    }

    /// The two words of a TLS descriptor. `base` answers for an object of
    /// `resolver`, by index.
    fn tls_descriptor(
        &self,
        resolver: &mut Resolver<'_, 'a>,
        base: &dyn Fn(usize) -> Option<TlsBase>,
        index: u64,
        addend: i64,
        entry: Bytes<'a>,
    ) -> Result<TlsBase, Error<'a>> {
        let invalid = || entry.error(ErrorKind::InvalidRelocation);
        // A null symbol describes a local offset in the requesting template.
        let mut owner = self;
        let mut value = 0;
        let mut owner_slot = None;
        if index != 0 {
            if index >= self.symbol_count {
                return Err(invalid());
            }
            let mut symbol = self.symbol(index)?;
            if symbol.binding != STB_LOCAL && symbol.visibility == STV_DEFAULT {
                let (slot, definition) = resolver.lookup(symbol.name)?.ok_or_else(|| Error {
                    detail: symbol.name,
                    ..entry.error(ErrorKind::UndefinedSymbol)
                })?;
                owner = &resolver.objects[slot];
                owner_slot = Some(slot);
                resolver.bound |= 1u128.checked_shl(slot as u32).unwrap_or(0);
                symbol = definition;
            }
            if symbol.kind != STT_TLS
                || !matches!(symbol.binding, STB_LOCAL | STB_GLOBAL | STB_WEAK)
                || !(1..=0xfeff).contains(&symbol.section)
            {
                return Err(owner.at(symbol.offset, ErrorKind::InvalidSymbol));
            }
            value = symbol.value;
        }

        let slot = owner_slot.or_else(|| {
            resolver
                .objects
                .iter()
                .position(|object| object.name() == self.name() && object.bias() == self.bias())
        });
        let offset = value
            .checked_add_signed(addend)
            .zip(owner.tls)
            .filter(|&(offset, template)| offset < template.mem_size as u64)
            .map(|(offset, _)| offset);
        slot.and_then(base)
            .zip(offset)
            .and_then(|([function, word], offset)| Some([function, word.checked_add(offset)?]))
            .ok_or_else(invalid)
    }

    /// Calculate stores from immutable file bytes for eager relocation.
    /// Discard the pending load on error. Stores emitted before the error
    /// may already have been applied to the pending image by the caller.
    pub fn relocate(self, scope: &[Self], write: impl FnMut(Patch)) -> Result<(), Error<'a>> {
        self.relocate_initial(&mut Resolver::new(scope), write)
    }

    pub(crate) fn relocate_initial(
        &self,
        resolver: &mut Resolver<'_, 'a>,
        write: impl FnMut(Patch),
    ) -> Result<(), Error<'a>> {
        let module = resolver
            .objects
            .iter()
            .filter(|object| object.tls.is_some())
            .position(|object| object.name() == self.name() && object.bias() == self.bias())
            .map_or(0, |slot| slot + 1);
        let objects = resolver.objects;
        let base = |slot| static_tls(objects.iter().copied(), slot);
        self.relocate_impl(resolver, &mut Bindings::new(), module, &base, write)
    }

    /// `bindings` is storage only: relocation clears it first, so dlopen
    /// can reuse one table, kept outside its stack frame, for each object.
    /// `tls_base` is that of `tls_descriptor`.
    #[cfg(feature = "interpreter")]
    pub(crate) fn relocate_with_module(
        &self,
        resolver: &mut Resolver<'_, 'a>,
        bindings: &mut Bindings,
        module: usize,
        tls_base: &dyn Fn(usize) -> Option<TlsBase>,
        write: impl FnMut(Patch),
    ) -> Result<(), Error<'a>> {
        self.relocate_impl(resolver, bindings, module, tls_base, write)
    }

    fn relocate_impl(
        &self,
        resolver: &mut Resolver<'_, 'a>,
        bindings: &mut Bindings,
        module: usize,
        tls_base: &dyn Fn(usize) -> Option<TlsBase>,
        mut write: impl FnMut(Patch),
    ) -> Result<(), Error<'a>> {
        let mut target = Target::EMPTY;
        bindings.clear();
        let applied = match self.rela {
            Some(table) => self.relocate_relative(table, &mut target, &mut write)?,
            None => 0,
        };
        for (table, first) in [(self.rela, applied), (self.plt, 0)] {
            let Some(table) = table else { continue };
            for pos in (first as u64 * RELA_SIZE..table.data.len() as u64).step_by(RELA_SIZE as usize) {
                #[cfg(test)]
                GENERIC_RECORDS.set(GENERIC_RECORDS.get() + 1);
                let entry = table.slice(pos, RELA_SIZE)?;
                let machine = self.image.machine;
                let info = entry.u64(8)?;
                let kind = info as u32;
                let tlsdesc = machine == Machine::Aarch64 && kind == R_AARCH64_TLSDESC;
                let size = if tlsdesc { 16 } else { 8 };
                let address = target.address(self.image, entry.u64(0)?, size, entry.offset)?;
                if machine == Machine::Aarch64 && address % 8 != 0 {
                    return Err(entry.error(ErrorKind::InvalidRelocation));
                }
                let index = info >> 32;
                let addend = entry.u64(16)? as i64;
                if tlsdesc {
                    let [function, word] =
                        self.tls_descriptor(resolver, tls_base, index, addend, entry)?;
                    write(Patch { address, value: function });
                    write(Patch { address: address + 8, value: word });
                    continue;
                }
                let value = match (machine, kind) {
                    (Machine::Amd64, R_X86_64_RELATIVE)
                    | (Machine::Aarch64, R_AARCH64_RELATIVE) => {
                        // Breenix's single-bias RELATIVE records name the null symbol.
                        if index != 0 {
                            return Err(entry.error(ErrorKind::InvalidRelocation));
                        }
                        self.bias()
                            .checked_add_signed(addend)
                            .ok_or_else(|| entry.error(ErrorKind::InvalidRelocation))?
                    }
                    // The result of S + A occupies an ELF word64, including signed addends.
                    // Breenix honors the explicit RELA addend for AArch64 JUMP_SLOT.
                    (Machine::Amd64, R_X86_64_64)
                    | (
                        Machine::Aarch64,
                        R_AARCH64_ABS64 | R_AARCH64_GLOB_DAT | R_AARCH64_JUMP_SLOT,
                    ) => self
                        .bind(resolver, bindings, index, entry.offset)?
                        .wrapping_add_signed(addend),
                    (Machine::Amd64, R_X86_64_GLOB_DAT | R_X86_64_JUMP_SLOT) => {
                        self.bind(resolver, bindings, index, entry.offset)?
                    }
                    // AMD64 psABI §4.4.1: the local-dynamic GOT pair names
                    // this object's module and has a 0 offset.
                    (Machine::Amd64, R_X86_64_DTPMOD64) if index == 0 && addend == 0 => {
                        if module == 0 {
                            return Err(entry.error(ErrorKind::InvalidRelocation));
                        }
                        module as u64
                    }
                    (_, kind) => return Err(entry.error(ErrorKind::UnsupportedRelocation(kind))),
                };
                write(Patch { address, value });
            }
        }
        Ok(())
    }

    /// Apply the RELATIVE records that DT_RELACOUNT says come first in
    /// `table`, and return how many were applied. Each record is checked as
    /// the generic path checks it: a record that is not RELATIVE against the
    /// null symbol ends this pass, and the generic path takes it from there.
    fn relocate_relative(
        &self,
        table: Bytes<'a>,
        target: &mut Target,
        write: &mut impl FnMut(Patch),
    ) -> Result<usize, Error<'a>> {
        let relative = u64::from(match self.image.machine {
            Machine::Amd64 => R_X86_64_RELATIVE,
            Machine::Aarch64 => R_AARCH64_RELATIVE,
        });
        let aligned = self.image.machine == Machine::Aarch64;
        let bias = self.bias();
        let count = usize::try_from(self.relative_count)
            .unwrap_or(usize::MAX)
            .min(table.data.len() / RELA_SIZE as usize);
        let records = table.data[..count * RELA_SIZE as usize].chunks_exact(RELA_SIZE as usize);
        for (index, record) in records.enumerate() {
            let word = |at: usize| u64::from_le_bytes(record[at..at + 8].try_into().unwrap());
            if word(8) != relative {
                return Ok(index);
            }
            let source = table.offset + (index as u64) * RELA_SIZE;
            let invalid = || Error {
                offset: source,
                ..table.error(ErrorKind::InvalidRelocation)
            };
            let address = target.address(self.image, word(0), 8, source)?;
            if aligned && address % 8 != 0 {
                return Err(invalid());
            }
            let value = bias.checked_add_signed(word(16) as i64).ok_or_else(invalid)?;
            write(Patch { address, value });
        }
        Ok(count)
    }

    /// `resolve`, once per symbol index of this object within one
    /// relocation pass. S depends only on the index and the scope order.
    fn bind(
        &self,
        resolver: &mut Resolver<'_, 'a>,
        bindings: &mut Bindings,
        index: u64,
        offset: u64,
    ) -> Result<u64, Error<'a>> {
        count!(binds += 1);
        if let Some(value) = bindings.get(index) {
            count!(binding_hits += 1);
            return Ok(value);
        }
        let value = self.resolve(resolver, index, offset)?;
        bindings.insert(index, value);
        Ok(value)
    }
}

/// The writable PT_LOAD the last relocation target fell in, in link-time
/// addresses. A target inside it needs no search of the loads.
struct Target {
    span: Range<u64>,
}

impl Target {
    const EMPTY: Self = Self { span: 0..0 };

    fn address<'a>(
        &mut self,
        image: Image<'a>,
        address: u64,
        size: u64,
        source: u64,
    ) -> Result<u64, Error<'a>> {
        let inside = address >= self.span.start
            && self.span.end.checked_sub(address).is_some_and(|left| size <= left);
        if !inside {
            self.span = image.load_span(address, size, PF_W, source)?;
        }
        // validate_loads checked that no biased PT_LOAD end overflows.
        Ok(image.bias + address)
    }
}

const BINDING_SLOTS: usize = 256;

/// S for recently resolved symbol indices of one object, direct-mapped by
/// index. Index 0 is not stored, so it marks an empty slot. The table is
/// 4 KiB, so dlopen keeps it in the registry rather than on its stack.
pub(crate) struct Bindings {
    slots: [(u64, u64); BINDING_SLOTS],
}

impl Bindings {
    pub(crate) const fn new() -> Self {
        Self {
            slots: [(0, 0); BINDING_SLOTS],
        }
    }

    fn clear(&mut self) {
        self.slots.fill((0, 0));
    }

    fn get(&self, index: u64) -> Option<u64> {
        let (stored, value) = self.slots[index as usize % BINDING_SLOTS];
        (index != 0 && stored == index).then_some(value)
    }

    fn insert(&mut self, index: u64, value: u64) {
        if index != 0 {
            self.slots[index as usize % BINDING_SLOTS] = (index, value);
        }
    }
}

type Definition<'a> = (usize, Symbol<'a>);

/// The order of this scope is fixed for the whole relocation batch.
pub(crate) struct Resolver<'scope, 'a> {
    objects: &'scope [Object<'a>],
    cache: ResolutionCache<'a, Option<Definition<'a>>>,
    /// The objects, by index, whose definitions relocations have taken.
    #[cfg_attr(not(feature = "interpreter"), allow(dead_code))]
    pub(crate) bound: u128,
}

impl<'scope, 'a> Resolver<'scope, 'a> {
    pub(crate) fn new(objects: &'scope [Object<'a>]) -> Self {
        Self {
            objects,
            cache: ResolutionCache::new(),
            bound: 0,
        }
    }

    /// Whether the first object, which an uncached lookup searches first,
    /// prefers its GNU hash table.
    fn prefers_gnu(&self) -> bool {
        self.objects
            .first()
            .is_some_and(|object| matches!(object.hash, SymbolHash::Gnu { .. }))
    }

    fn lookup(&mut self, name: &'a [u8]) -> Result<Option<Definition<'a>>, Error<'a>> {
        self.lookup_hashed(name, None)
    }

    /// `gnu`, when given, is the GNU hash of `name`.
    fn lookup_hashed(
        &mut self,
        name: &'a [u8],
        gnu: Option<u32>,
    ) -> Result<Option<Definition<'a>>, Error<'a>> {
        let Some(first) = self.objects.first() else {
            return Ok(None);
        };
        let query = match gnu {
            Some(hash) => SymbolName::with_gnu(name, hash),
            None => SymbolName::new(name),
        };
        count!(scope_lookups += 1);
        // On a cache miss the first object is always searched. Use its
        // preferred hash here and reuse that computation in the search.
        let hash = first.name_hash(&query);
        if let Some(value) = self.cache.get(0, name, hash) {
            count!(scope_cache_hits += 1);
            return Ok(value);
        }
        let mut definition = None;
        for (slot, object) in self.objects.iter().enumerate() {
            if let Some(symbol) = object.lookup_symbol(&query)? {
                definition = Some((slot, symbol));
                break;
            }
        }
        self.cache.insert(0, name, hash, definition);
        Ok(definition)
    }
}

const CACHE_SLOTS: usize = 256;

#[derive(Clone, Copy)]
struct CachedResolution<'a, T> {
    scope: usize,
    hash: u32,
    name: &'a [u8],
    value: T,
}

/// Bounded storage usable before libc is initialized. Collisions replace an
/// entry. The complete name and scope must match before returning a hit.
pub(crate) struct ResolutionCache<'a, T> {
    entries: [Option<CachedResolution<'a, T>>; CACHE_SLOTS],
}

impl<'a, T: Copy> ResolutionCache<'a, T> {
    pub(crate) fn new() -> Self {
        Self {
            entries: [None; CACHE_SLOTS],
        }
    }

    fn slot(scope: usize, hash: u32) -> usize {
        (scope ^ (hash ^ (hash >> 16)) as usize) & (CACHE_SLOTS - 1)
    }

    pub(crate) fn get(&self, scope: usize, name: &[u8], hash: u32) -> Option<T> {
        let entry = self.entries[Self::slot(scope, hash)]?;
        (entry.scope == scope && entry.hash == hash && entry.name == name)
            .then_some(entry.value)
    }

    pub(crate) fn insert(&mut self, scope: usize, name: &'a [u8], hash: u32, value: T) {
        self.entries[Self::slot(scope, hash)] = Some(CachedResolution {
            scope,
            hash,
            name,
            value,
        });
    }
}

fn string<'a>(strings: Bytes<'a>, entry: Entry) -> Result<LinkString<'a>, Error<'a>> {
    let start = usize::try_from(entry.value).ok();
    let bytes = start
        .and_then(|start| strings.data.get(start..))
        // core's NUL search reads a word at a time; names here average
        // about 135 bytes in librustc_driver.
        .and_then(|tail| core::ffi::CStr::from_bytes_until_nul(tail).ok())
        .map(core::ffi::CStr::to_bytes)
        .inspect(|bytes| count!(nul_scans += 1, nul_scan_bytes += bytes.len() + 1))
        .ok_or_else(|| Error {
            offset: entry.offset,
            ..strings.error(ErrorKind::InvalidString)
        })?;
    Ok(LinkString {
        bytes,
        offset: entry.offset,
    })
}
