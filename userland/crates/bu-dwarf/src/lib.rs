//! DWARF 5 §6.2 line tables and §3.3 subprograms.
#![forbid(unsafe_code)]
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (data, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(data)
    }
    fn num(&mut self, n: usize) -> Option<u64> {
        let mut bytes = [0; 8];
        bytes.get_mut(..n)?.copy_from_slice(self.take(n)?);
        Some(u64::from_le_bytes(bytes))
    }
    fn string(&mut self) -> Option<&'a [u8]> {
        let n = self.0.iter().position(|&x| x == 0)?;
        Some(&self.take(n + 1)?[..n])
    }
    fn leb(&mut self, signed: bool) -> Option<u64> {
        let mut value = 0;
        for shift in (0..64).step_by(7) {
            let b = self.num(1)?;
            if shift == 63 && b > 1 && !(signed && b == 127) {
                return None;
            }
            value |= (b & 127) << shift;
            if b & 128 == 0 {
                if signed && b & 64 != 0 && shift < 57 {
                    value |= u64::MAX << (shift + 7)
                }
                return Some(value);
            }
        }
        None
    }
    fn uleb(&mut self) -> Option<u64> {
        self.leb(false)
    }
    fn unit(&mut self) -> Option<(Self, usize)> {
        let size = self.num(4)?;
        let (n, width) = if size == u32::MAX as u64 {
            (self.num(8)?, 8)
        } else {
            (size, 4)
        };
        Some((Self(self.take(n as usize)?), width))
    }

    // DWARF 5 §7.5.4. Consume the entire form even for unneeded attributes.
    fn value(
        &mut self,
        form: u64,
        width: usize,
        address: usize,
        strings: &Strings<'a>,
    ) -> Option<(u64, &'a [u8])> {
        let n = match form {
            1 => self.num(address)?,
            3 | 4 | 9 | 10 | 24 => {
                let len = match form {
                    3 => self.num(2)?,
                    4 => self.num(4)?,
                    10 => self.num(1)?,
                    _ => self.uleb()?,
                };
                return Some((len, self.take(len as usize)?));
            }
            5 | 18 | 38 | 42 => self.num(2)?,
            6 | 19 | 28 | 40 | 44 => self.num(4)?,
            7 | 20 | 32 | 36 => self.num(8)?,
            8 => return Some((0, self.string()?)),
            11 | 12 | 17 | 37 | 41 => self.num(1)?,
            13 => self.leb(true)?,
            14 | 31 => {
                let i = self.num(width)?;
                let source = if form == 14 {
                    strings.debug
                } else {
                    strings.lines
                };
                return Some((i, Reader(source.get(i as usize..)?).string()?));
            }
            15 | 21 | 26 | 27 | 34 | 35 => self.uleb()?,
            16 | 23 | 29 => self.num(width)?,
            25 => 1,
            30 => {
                self.take(16)?;
                0
            }
            39 | 43 => self.num(3)?,
            _ => return None,
        };
        Some((n, b""))
    }
}

struct Strings<'a> {
    debug: &'a [u8],
    lines: &'a [u8],
}
struct Source<'a> {
    name: &'a [u8],
    directory: usize,
}
struct Unit<'a> {
    directories: Vec<Source<'a>>,
    files: Vec<Source<'a>>,
    rows: Vec<Row>,
    functions: Vec<Function<'a>>,
    /// The variables that have one fixed address, which `lo` holds.
    variables: Vec<Function<'a>>,
    base: &'a [u8],
}
struct Row {
    lo: u64,
    hi: u64,
    file: usize,
    line: i64,
    discriminator: u64,
}

#[derive(Default)]
struct Function<'a> {
    lo: u64,
    hi: u64,
    name: &'a [u8],
    call_file: usize,
    call_line: u64,
    file: usize,
    line: u64,
    origin: u64,
    inline: bool,
}

fn sources<'a>(
    header: &mut Reader<'a>,
    width: usize,
    strings: &Strings<'a>,
    v5: bool,
    files: bool,
) -> Option<Vec<Source<'a>>> {
    let mut entries = vec![];
    if v5 {
        let mut fields = vec![];
        for _ in 0..header.num(1)? {
            fields.push((header.uleb()?, header.uleb()?))
        }
        let count = header.uleb()?;
        if count > header.0.len() as u64 {
            return None;
        }
        for _ in 0..count {
            let (mut directory, mut name) = (0, None);
            for &(kind, form) in &fields {
                let (value, path) = header.value(form, width, 8, strings)?;
                match kind {
                    1 => name = Some(path),
                    2 => directory = value as usize,
                    _ => {}
                }
            }
            entries.push(Source {
                name: name?,
                directory,
            });
        }
    } else {
        entries.push(Source {
            name: b"",
            directory: 0,
        });
        loop {
            let name = header.string()?;
            if name.is_empty() {
                break;
            }
            let mut directory = 0;
            if files {
                directory = header.uleb()? as usize;
                header.uleb()?;
                header.uleb()?;
            }
            entries.push(Source { name, directory });
        }
    }
    Some(entries)
}

fn line_unit<'a>(mut data: Reader<'a>, width: usize, strings: &Strings<'a>) -> Option<Unit<'a>> {
    let version = data.num(2)?;
    if !(2..=5).contains(&version) {
        return None;
    }
    let address = if version == 5 {
        let n = data.num(1)?;
        if data.num(1)? != 0 {
            return None;
        }
        n as usize
    } else {
        8
    };
    let len = data.num(width)?;
    let mut h = Reader(data.take(len as usize)?);
    let step = h.num(1)?;
    if version >= 4 && h.num(1)? != 1 {
        return None;
    }
    h.num(1)?;
    let base = h.num(1)? as i8 as i64;
    let range = h.num(1)?;
    let first = h.num(1)?;
    if range == 0 || first == 0 {
        return None;
    }
    let lengths = h.take(first as usize - 1)?;
    let directories = sources(&mut h, width, strings, version == 5, false)?;
    let mut files = sources(&mut h, width, strings, version == 5, true)?;
    let mut rows = vec![];
    let mut previous: Option<Row> = None;
    let (mut pc, mut file, mut line, mut discriminator) = (0u64, 1usize, 1i64, 0);
    while !data.0.is_empty() {
        let op = data.num(1)?;
        let mut end = false;
        match op {
            n if n >= first => {
                let adjusted = n - first;
                pc = pc.checked_add(step * (adjusted / range))?;
                line = line.checked_add(base + (adjusted % range) as i64)?;
            }
            0 => {
                let len = data.uleb()?;
                let mut ext = Reader(data.take(len as usize)?);
                match ext.num(1)? {
                    1 => end = true,
                    2 => {
                        pc = ext.num(address)?;
                        continue;
                    }
                    3 => {
                        files.push(Source {
                            name: ext.string()?,
                            directory: ext.uleb()? as usize,
                        });
                        continue;
                    }
                    4 => {
                        discriminator = ext.uleb()?;
                        continue;
                    }
                    _ => continue,
                }
            }
            1 => {}
            2 => {
                pc = pc.checked_add(step.checked_mul(data.uleb()?)?)?;
                continue;
            }
            3 => {
                line = line.checked_add(data.leb(true)? as i64)?;
                continue;
            }
            4 => {
                file = data.uleb()? as usize;
                continue;
            }
            8 => {
                pc = pc.checked_add(step * ((255 - first) / range))?;
                continue;
            }
            9 => {
                pc = pc.checked_add(data.num(2)?)?;
                continue;
            }
            _ => {
                for _ in 0..lengths[op as usize - 1] {
                    data.uleb()?;
                }
                continue;
            }
        }
        if let Some(mut row) = previous.take() {
            if pc > row.lo {
                row.hi = pc;
                rows.push(row)
            }
        }
        if end {
            pc = 0;
            file = 1;
            line = 1
        } else {
            previous = Some(Row {
                lo: pc,
                hi: pc,
                file,
                line,
                discriminator,
            })
        }
        discriminator = 0;
    }
    rows.sort_by_key(|row| row.lo);
    Some(Unit {
        directories,
        files,
        rows,
        functions: vec![],
        variables: vec![],
        base: b"",
    })
}

fn info_unit<'a>(
    mut data: Reader<'a>,
    width: usize,
    abbrev: &[u8],
    strings: &Strings<'a>,
    units: &mut BTreeMap<usize, Unit<'a>>,
) -> Option<()> {
    let size = data.0.len() + if width == 4 { 4 } else { 12 };
    let version = data.num(2)?;
    let (address, offset) = if version == 5 {
        if data.num(1)? != 1 {
            return None;
        }
        (data.num(1)? as usize, data.num(width)?)
    } else {
        let off = data.num(width)?;
        (data.num(1)? as usize, off)
    };
    let mut codes = BTreeMap::new();
    let mut table = Reader(abbrev.get(offset as usize..)?);
    loop {
        let code = table.uleb()?;
        if code == 0 {
            break;
        }
        let tag = table.uleb()?;
        table.num(1)?;
        let mut attrs = vec![];
        loop {
            let (key, form) = (table.uleb()?, table.uleb()?);
            if key == 0 {
                break;
            }
            attrs.push((key, form, if form == 33 { table.leb(true)? } else { 0 }));
        }
        codes.insert(code, (tag, attrs));
    }
    let mut names = BTreeMap::new();
    let mut functions = vec![];
    let mut variables = vec![];
    let mut line_table = None;
    let mut base = b"".as_slice();
    while !data.0.is_empty() {
        let cursor = data.0.len();
        let code = data.uleb()?;
        if code == 0 {
            continue;
        }
        let (tag, attrs) = codes.get(&code)?;
        let mut function = Function {
            inline: *tag == 29,
            ..Function::default()
        };
        let mut relative = false;
        let mut fixed = false;
        for &(key, form, constant) in attrs {
            let (value, text) = if form == 33 {
                (constant, b"".as_slice())
            } else {
                data.value(form, width, address, strings)?
            };
            match key {
                3 if function.name.is_empty() => function.name = text,
                110 | 0x2007 => function.name = text,
                16 if *tag == 17 => line_table = Some(value as usize),
                17 => function.lo = value,
                18 => {
                    function.hi = value;
                    relative = form != 1
                }
                27 if *tag == 17 => base = text,
                49 | 71 => function.origin = value,
                58 => function.file = value as usize,
                59 => function.line = value,
                // DW_OP_addr, alone in the location of a variable.
                2 if *tag == 52 && text.len() == 1 + address && text[0] == 3 => {
                    function.lo = Reader(&text[1..]).num(address)?;
                    function.hi = function.lo;
                    fixed = true;
                }
                88 => function.call_file = value as usize,
                89 => function.call_line = value,
                _ => {}
            }
        }
        if matches!(tag, 29 | 46 | 52) {
            let position = (size - cursor) as u64;
            if !function.name.is_empty() {
                names.insert(position, (function.name, function.file, function.line));
            }
            if fixed {
                variables.push(function);
                continue;
            }
            if relative {
                function.hi = function.lo.checked_add(function.hi)?
            }
            if function.hi > function.lo {
                functions.push(function)
            }
        }
    }
    let unit = units.get_mut(&line_table?)?;
    for function in functions.iter_mut().chain(&mut variables) {
        if let Some(&(name, file, line)) = names.get(&function.origin) {
            function.name = name;
            if function.line == 0 {
                (function.file, function.line) = (file, line)
            }
        }
    }
    unit.base = base;
    unit.functions = functions;
    unit.variables = variables;
    Some(())
}

pub struct Debug<'a>(BTreeMap<usize, Unit<'a>>);
pub struct Frame<'a> {
    pub file: Vec<u8>,
    pub line: u64,
    pub function: &'a [u8],
    pub discriminator: u64,
}

impl<'a> Debug<'a> {
    pub fn parse(section: impl Fn(&[u8]) -> &'a [u8]) -> Self {
        let strings = Strings {
            debug: section(b".debug_str"),
            lines: section(b".debug_line_str"),
        };
        let lines = section(b".debug_line");
        let mut data = Reader(lines);
        let mut units = BTreeMap::new();
        while !data.0.is_empty() {
            let pos = lines.len() - data.0.len();
            let Some((unit, width)) = data.unit() else {
                break;
            };
            if let Some(parsed) = line_unit(unit, width, &strings) {
                units.insert(pos, parsed);
            }
        }
        let mut info = Reader(section(b".debug_info"));
        let abbrev = section(b".debug_abbrev");
        while let Some((unit, width)) = info.unit() {
            info_unit(unit, width, abbrev, &strings, &mut units);
        }
        Self(units)
    }

    /// The file and line that declare the function or the variable at an address.
    pub fn declaration(&self, address: u64, function: bool) -> Option<(Vec<u8>, u64)> {
        self.0.values().find_map(|unit| {
            let list = if function {
                &unit.functions
            } else {
                &unit.variables
            };
            let found = list
                .iter()
                .find(|f| f.lo == address && !f.inline && f.line != 0)?;
            Some((unit.path(found.file), found.line))
        })
    }

    pub fn frames(&self, pc: u64) -> Vec<Frame<'a>> {
        for unit in self.0.values() {
            let end = unit.rows.partition_point(|row| row.lo <= pc);
            let Some(row) = unit.rows[..end].last().filter(|row| pc < row.hi) else {
                continue;
            };
            let mut functions = unit
                .functions
                .iter()
                .filter(|f| f.lo <= pc && pc < f.hi)
                .collect::<Vec<_>>();
            functions.sort_by_key(|f| f.hi - f.lo);
            let mut output = vec![];
            let (mut file, mut line, mut disc) =
                (row.file, row.line.max(0) as u64, row.discriminator);
            for func in functions {
                let name = if func.inline && func.origin == 0 {
                    b"".as_slice()
                } else {
                    func.name
                };
                output.push(Frame {
                    file: unit.path(file),
                    line,
                    function: name,
                    discriminator: disc,
                });
                if !func.inline {
                    return output;
                }
                file = func.call_file;
                line = func.call_line;
                disc = 0;
            }
            output.push(Frame {
                file: unit.path(file),
                line,
                function: b"",
                discriminator: disc,
            });
            return output;
        }
        vec![]
    }
}
impl Unit<'_> {
    fn path(&self, index: usize) -> Vec<u8> {
        let Some(file) = self.files.get(index) else {
            return b"??".to_vec();
        };
        let mut result = vec![];
        let dir = self
            .directories
            .get(file.directory)
            .map_or(b"".as_slice(), |d| d.name);
        for part in [self.base, dir, file.name] {
            if part.is_empty() {
                continue;
            }
            if part.starts_with(b"/") {
                result.clear()
            }
            if !result.is_empty() && !result.ends_with(b"/") {
                result.push(b'/')
            }
            result.extend(part)
        }
        result
    }
}
