//! Stage all edits in bu-part. A separate confirmation is required for each save.
use bu_part::{Partition, Table};
use bu_screen::{Decoder, Input, InputMode, Key, Prompt, Screen, Terminal};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Error, IsTerminal, Result},
    os::unix::ffi::OsStrExt,
    time::Duration,
};

#[derive(Clone, Copy)]
struct Row {
    slot: Option<usize>,
    start: usize,
    size: usize,
}

// Include gaps in disk order, independently of partition numbering.
fn rows(t: &Table) -> Vec<Row> {
    let mut parts: Vec<_> = t.parts().collect();
    parts.sort_by_key(|(_, p)| p.start);
    let mut rows = Vec::new();
    let mut next = t.first;
    let gap = |rows: &mut Vec<Row>, start: usize, end: usize| {
        let aligned = start.next_multiple_of(2048);
        let start = if t.sectors >= 8192 && aligned < end {
            aligned
        } else {
            start
        };
        if start < end {
            rows.push(Row {
                slot: None,
                start,
                size: end - start,
            });
        }
    };
    for (slot, p) in parts {
        gap(&mut rows, next, p.start);
        rows.push(Row {
            slot: Some(slot - 1),
            start: p.start,
            size: p.size,
        });
        next = p.start + p.size;
    }
    gap(&mut rows, next, t.last + 1);
    rows
}

fn sectors(input: &[u8], default: usize) -> Result<usize> {
    let input = input.trim_ascii();
    if input.is_empty() {
        return Ok(default);
    }
    let invalid = || Error::other("invalid size");
    let n = input.iter().take_while(|c| c.is_ascii_digit()).count();
    let suffix = input[n..].to_ascii_uppercase();
    let suffix = suffix.strip_suffix(b"IB").unwrap_or(&suffix);
    let power = match suffix {
        [] | b"B" => 0,
        [c] => {
            b"KMGTPEZY"
                .iter()
                .position(|k| k == c)
                .ok_or_else(invalid)?
                + 1
        }
        _ => return Err(invalid()),
    };
    let bytes = std::str::from_utf8(&input[..n])
        .ok()
        .and_then(|s| s.parse::<u128>().ok())
        .and_then(|v| v.checked_mul(1 << (10 * power)))
        .filter(|&v| v > 0)
        .ok_or_else(invalid)?;
    bytes.div_ceil(512).try_into().map_err(|_| invalid())
}

// Validate a staged edit before exposing the new layout to the cursor.
fn replace(t: &mut Table, slot: usize, part: Partition) -> Result<()> {
    let original = t.slots[slot].replace(part);
    if let Err(e) = t.validate() {
        t.slots[slot] = original;
        return Err(e);
    }
    Ok(())
}

struct Ui {
    terminal: Terminal,
    keys: Decoder,
    screen: Option<Screen<io::Stdout>>,
    lines: Vec<Vec<u8>>,
    color: bool,
    read_only: bool,
}

impl Ui {
    fn key(&mut self, status: &[u8]) -> Result<Option<Key>> {
        loop {
            if let Some(screen) = &mut self.screen {
                let (height, width) = self.terminal.size();
                let mut lines = self.lines.clone();
                lines.truncate(height.saturating_sub(1));
                lines.push(status.to_vec());
                for line in &mut lines {
                    line.truncate(width.saturating_sub(1));
                    if self.color && line.first() == Some(&b'>') {
                        let mut marked = b"\x1b[36m".to_vec();
                        marked.extend_from_slice(line);
                        marked.extend_from_slice(b"\x1b[39m");
                        *line = marked;
                    }
                }
                screen.draw(height, width, &lines, false)?;
            }
            match self.keys.read(&mut self.terminal, Duration::MAX)? {
                Input::Key(Key::Byte(3 | 4)) | Input::Eof | Input::Signal(_) => return Ok(None),
                Input::Key(key) => return Ok(Some(key)),
                Input::Suspend => {
                    if let Some(screen) = &mut self.screen {
                        screen.suspend(&self.terminal, false)?;
                    }
                }
                Input::Resize | Input::Timeout => (),
            }
        }
    }

    fn prompt(&mut self, label: &str) -> Result<Option<Vec<u8>>> {
        let mut input = Prompt::default();
        loop {
            let mut status = label.as_bytes().to_vec();
            status.extend_from_slice(input.line());
            let Some(key) = self.key(&status)? else {
                return Err(Error::other("input interrupted"));
            };
            if key == Key::Escape {
                return Ok(None);
            }
            if let Some(bytes) = input.edit(key) {
                return Ok(Some(bytes));
            }
        }
    }

    fn display(&mut self, table: &Table, layout: &[Row], cursor: usize, extra: bool, menu: usize) {
        let mode = if self.read_only { "  [read-only]" } else { "" };
        self.lines = vec![
            format!(
                "cfdisk   {}   {} sectors of 512 bytes{mode}",
                table.label(),
                table.sectors
            )
            .into_bytes(),
            b"   #       Start         End     Sectors  Type".to_vec(),
        ];
        let visible = self.terminal.size().0.saturating_sub(6).max(1);
        for (i, row) in layout
            .iter()
            .enumerate()
            .skip(cursor.saturating_sub(visible - 1))
            .take(visible)
        {
            let (slot, boot, kind) = match row.slot {
                None => (String::new(), ' ', "Free space"),
                Some(s) => {
                    let p = table.slots[s].as_ref().unwrap();
                    (
                        (s + 1).to_string(),
                        if p.boot { '*' } else { ' ' },
                        p.kind.as_str(),
                    )
                }
            };
            let marker = if i == cursor { '>' } else { ' ' };
            self.lines.push(
                format!(
                    "{marker}{slot:>3}{boot}{:>11}{:>12}{:>12}  {kind}",
                    row.start,
                    row.start + row.size - 1,
                    row.size
                )
                .into_bytes(),
            );
        }
        if extra {
            let mut detail = format!("Disk ID {}", table.id);
            if let Some(s) = layout[cursor].slot {
                let p = table.slots[s].as_ref().unwrap();
                if table.gpt {
                    detail = format!("{}  Name {:?}  Flags {:#x}", p.uuid, p.name, p.attributes);
                }
            }
            self.lines.push(detail.into_bytes());
        }
        let mut bar = String::new();
        for (i, (_, title)) in MENU.iter().enumerate() {
            if i == menu {
                bar.push_str(&format!("[{title}]"));
            } else {
                bar.push_str(&format!(" {title} "));
            }
        }
        self.lines.push(bar.into_bytes());
    }

    fn edit(
        &mut self,
        key: u8,
        row: Row,
        table: &mut Table,
        file: &mut File,
    ) -> Result<&'static str> {
        match key {
            b'n' if row.slot.is_none() => {
                let slot = table.slots.iter().position(Option::is_none)
                    .ok_or_else(|| Error::other("no free partition slots"))?;
                if let Some(input) = self.prompt(&format!("Partition size [{} bytes]: ", row.size * 512))? {
                    let size = sectors(&input, row.size)?;
                    if size > row.size {
                        return Err(Error::other("partition exceeds free space"));
                    }
                    let part = Partition {
                        start: row.start, size, boot: false, kind: sfdisk::kind(table.gpt, "L")?,
                        uuid: bu_part::random()?, name: String::new(), attributes: 0,
                    };
                    replace(table, slot, part)?;
                }
            }
            b'b' | b'd' | b'r' | b't' => {
                let Some(slot) = row.slot else { return Ok("Select a partition first") };
                let mut part = table.slots[slot].clone().unwrap();
                match key {
                    b'd' => {
                        table.slots[slot] = None;
                        return Ok("Deleted in memory");
                    }
                    b'b' if table.gpt => return Ok("Boot flags require a DOS label"),
                    b'b' => part.boot = !part.boot,
                    b'r' => {
                        if let Some(input) = self.prompt(&format!("New size [{} bytes]: ", part.size * 512))? {
                            part.size = sectors(&input, part.size)?;
                        }
                    }
                    _ => if let Some(input) = self.prompt("Type (linux, swap, uefi, lvm, raid, or code): ")? {
                        let code = std::str::from_utf8(input.trim_ascii()).map_err(|_| Error::other("invalid type"))?;
                        if !code.is_empty() {
                            part.kind = sfdisk::kind(table.gpt, code)?;
                        }
                    },
                }
                replace(table, slot, part)?;
            }
            b's' => table.slots.sort_by_key(|p| p.as_ref().map_or(usize::MAX, |p| p.start)),
            b'u' => if let Some(name) = self.prompt("New script file: ")? {
                super::dump(table, OsStr::from_bytes(&name))?;
                return Ok("Script saved");
            },
            b'W' => {
                if self.read_only {
                    return Err(Error::other("read-only"));
                }
                if self.prompt("Write the table? Type yes to confirm: ")?.as_deref() == Some(b"yes") {
                    table.save(file)?;
                    return Ok("Partition table written");
                }
                return Ok("Write canceled");
            }
            b'h' | b'?' => return Ok("n new, d delete, t type, r resize, b boot, s sort, u dump, x details, W write, and q quit"),
            _ => return Ok("Use h for help"),
        }
        Ok("")
    }
}

const MENU: &[(u8, &str)] = &[
    (b'n', "New"),
    (b'd', "Delete"),
    (b'r', "Resize"),
    (b't', "Type"),
    (b'b', "Boot"),
    (b's', "Sort"),
    (b'u', "Dump"),
    (b'x', "Extra"),
    (b'W', "Write"),
    (b'h', "Help"),
    (b'q', "Quit"),
];

pub(super) fn run(
    file: &mut File,
    table: Option<Table>,
    sectors: usize,
    read_only: bool,
    color: bool,
) -> Result<()> {
    let interactive = io::stdin().is_terminal() && io::stdout().is_terminal();
    let (terminal, screen) = if interactive {
        let tty = Terminal::open_in(InputMode::Cbreak)?;
        let mut screen = Screen::new(io::stdout(), color)?;
        screen.bracketed_paste(true)?;
        (tty, Some(screen))
    } else {
        (
            Terminal::open_input(InputMode::Line { catch_term: true })?,
            None,
        )
    };
    let mut ui = Ui {
        terminal,
        screen,
        color,
        read_only,
        keys: Decoder::default(),
        lines: Vec::new(),
    };
    let mut table = match table {
        Some(t) => t,
        None => {
            ui.lines
                .push(b"Choose a label for the new partition table.".to_vec());
            let Some(label) = ui.prompt("Label (gpt or dos, q quits): ")? else {
                return Ok(());
            };
            let gpt = match label.to_ascii_lowercase().as_slice() {
                b"g" | b"gpt" | b"" => true,
                b"d" | b"dos" | b"mbr" => false,
                b"q" => return Ok(()),
                _ => return Err(Error::other("unknown label")),
            };
            Table::new(sectors, gpt)?
        }
    };
    let mut cursor = 0;
    let mut menu = 0;
    let mut extra = false;
    let mut status = String::new();
    loop {
        let layout = rows(&table);
        cursor = cursor.min(layout.len() - 1);
        if interactive {
            ui.display(&table, &layout, cursor, extra, menu);
        }
        let Some(input) = ui.key(status.as_bytes())? else {
            return Ok(());
        };
        let action = match input {
            Key::Byte(b'W') => b'W',
            Key::Byte(c) => c.to_ascii_lowercase(),
            Key::Enter => MENU[menu].0,
            Key::Up => {
                cursor = cursor.saturating_sub(1);
                continue;
            }
            Key::Down => {
                cursor += 1;
                continue;
            }
            Key::Left => {
                menu = (menu + MENU.len() - 1) % MENU.len();
                continue;
            }
            Key::Right => {
                menu = (menu + 1) % MENU.len();
                continue;
            }
            _ => continue,
        };
        match action {
            b'q' => return Ok(()),
            b'x' => extra = !extra,
            _ => {
                status = match ui.edit(action, layout[cursor], &mut table, file) {
                    Ok(message) => message.into(),
                    Err(e) if interactive && action != b'W' => e.to_string(),
                    Err(e) => return Err(e),
                }
            }
        }
    }
}
