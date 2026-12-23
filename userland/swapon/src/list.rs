//! The areas in use: --show's table, and --summary's copy of /proc/swaps.
use bu_swap::{system::Active, Found};
use bu_table::{Column as Heading, Format, Table};
use std::{
    fs::File,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Column {
    Name,
    Type,
    Size,
    Used,
    Priority,
    Uuid,
    Label,
}
use Column::*;

/// Every column, in --output-all's order. The first five are the default.
pub const ALL: [Column; 7] = [Name, Type, Size, Used, Priority, Uuid, Label];
const DEFAULT: usize = 5;

impl Column {
    fn heading(self) -> Heading {
        match self {
            Name => Heading::text("NAME"),
            Type => Heading::text("TYPE"),
            Size => Heading::number("SIZE", 0),
            Used => Heading::number("USED", 0),
            Priority => Heading::number("PRIO", 0),
            Uuid => Heading::text("UUID"),
            Label => Heading::text("LABEL"),
        }
    }
}

/// The columns a list names. The error is as `bu_table::list` gives it.
pub fn columns(names: &[u8]) -> Result<Vec<Column>, Option<String>> {
    bu_table::list(names, |name| {
        ALL.into_iter().find(|column| column.heading().name.as_bytes().eq_ignore_ascii_case(name))
    })
}

pub struct Layout {
    pub columns: Vec<Column>,
    pub headings: bool,
    pub raw: bool,
    pub bytes: bool,
}

impl Default for Layout {
    fn default() -> Self {
        Self { columns: ALL[..DEFAULT].to_vec(), headings: true, raw: false, bytes: false }
    }
}

/// The UUID and label in the area's own header, where it can be read.
fn names(area: &Active) -> Option<(String, Vec<u8>)> {
    let mut file = File::open(&area.name).ok()?;
    bu_swap::scan(&mut file, 0).ok()?.into_iter().find(|found| matches!(found, Found::Area { .. }))?;
    let (uuid, label) = bu_swap::read_names(&mut file).ok()?;
    let uuid = if uuid == [0; 16] { String::new() } else { bu_uuid::Uuid(uuid).to_string() };
    Some((uuid, label))
}

impl Layout {
    pub fn print(&self, active: &[Active], out: &mut dyn Write) -> io::Result<()> {
        if active.is_empty() {
            return Ok(());
        }
        let size = |kib: u64| {
            let bytes = kib.saturating_mul(1024);
            if self.bytes { bytes.to_string() } else { lsmem::human(bytes) }.into_bytes()
        };
        let row = |area: &Active| {
            // Open the area only when a column shows what is in it.
            let named = self.columns.iter().any(|column| matches!(column, Uuid | Label));
            let (uuid, label) = if named { names(area) } else { None }.unwrap_or_default();
            let cell = |column: &Column| match column {
                Name => area.name.as_bytes().to_vec(),
                Type => area.kind.as_bytes().to_vec(),
                Size => size(area.size),
                Used => size(area.used),
                Priority => area.priority.to_string().into_bytes(),
                Uuid => uuid.clone().into_bytes(),
                Label => label.clone(),
            };
            self.columns.iter().map(cell).collect()
        };
        let table = Table {
            columns: self.columns.iter().map(|column| column.heading()).collect(),
            rows: active.iter().map(row).collect(),
            ..Table::default()
        };
        table.print(out, if self.raw { Format::Raw } else { Format::Table }, self.headings)
    }
}

/// The areas as /proc/swaps lists them.
pub fn summary(active: &[Active], out: &mut dyn Write) -> io::Result<()> {
    if active.is_empty() {
        return Ok(());
    }
    writeln!(out, "Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority")?;
    for area in active {
        let name = area.name.as_bytes();
        out.write_all(name)?;
        // A tab stop short of the headings for the longer type.
        let pad = 40usize.saturating_sub(name.len()).max(1);
        let tab = if area.kind == "file" { "\t" } else { "" };
        write!(out, "{:pad$}", "")?;
        out.write_all(area.kind.as_bytes())?;
        writeln!(out, "\t{tab}{}\t\t{}\t\t{}", area.size, area.used, area.priority)?;
    }
    Ok(())
}
