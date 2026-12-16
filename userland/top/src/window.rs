//! top(1) §§3b, 4 and 5. Store column identity independently of position.
use super::{Filter, Options, Predicate, FIELDS, UNAVAILABLE};
use std::{
    collections::BTreeSet,
    ops::{Deref, DerefMut},
};

pub(super) fn fields() -> impl Iterator<Item = &'static str> {
    // -O stays aligned with the captured version. Newer names from §3a.
    FIELDS
        .split_ascii_whitespace()
        .chain(["CLS", "Docker", "nFD"])
}
pub(super) fn field(raw: &[u8]) -> Option<&'static str> {
    fields().find(|name| name.as_bytes() == raw)
}
pub(super) fn unavailable(name: &str) -> bool {
    UNAVAILABLE.split_ascii_whitespace().any(|v| v == name)
}
pub(super) fn text(name: &str) -> bool {
    matches!(
        name,
        "USER"
            | "RUSER"
            | "SUSER"
            | "GROUP"
            | "S"
            | "TTY"
            | "COMMAND"
            | "EXE"
            | "ENVIRON"
            | "SUPGRPS"
            | "SUPGIDS"
            | "WCHAN"
            | "CGROUPS"
            | "CGNAME"
            | "Docker"
            | "LXC"
            | "CLS"
            | "Flags"
    )
}
pub(super) fn counter(name: &str) -> bool {
    matches!(
        name,
        "ioR" | "ioW" | "ioRop" | "ioWop" | "nMin" | "nMaj" | "vMn" | "vMj"
    )
}
pub(super) fn memory(name: &str) -> bool {
    matches!(
        name,
        "VIRT"
            | "RES"
            | "SHR"
            | "RSS"
            | "SWAP"
            | "USED"
            | "DATA"
            | "CODE"
            | "PSS"
            | "USS"
            | "PSan"
            | "PSfd"
            | "PSsh"
            | "RSan"
            | "RSfd"
            | "RSsh"
            | "RSlk"
    )
}

#[derive(Default)]
pub struct Window {
    pub(super) name: Vec<u8>,
    pub(super) fields: Vec<&'static str>,
    pub(super) hidden: BTreeSet<&'static str>,
    pub(super) off: bool,
    pub(super) active: bool,
    pub(super) cumulative: bool,
    pub(super) filter: Option<Filter>,
    pub(super) limit: usize,
    pub(super) offset: usize,
    pub(super) column: usize,
    pub(super) numeric_left: bool,
    pub(super) text_right: bool,
    pub(super) suppress_zero: bool,
    pub(super) mark_sort: bool,
    pub(super) forest: bool,
    pub(super) focus: Option<u32>,
    pub(super) collapsed: BTreeSet<u32>,
    pub(super) search: Vec<u8>,
    pub(super) locate_next: Option<bool>,
    pub(super) predicates: Vec<Predicate>,
    pub(super) color: bool,
    pub(super) colors: [u8; 5],
    pub(super) no_bold: bool,
    pub(super) highlight: bool,
    pub(super) reverse: bool,
    pub(super) coordinates: bool,
    pub(super) hide_load: bool,
    pub(super) cpu_mode: u8,
    pub(super) mem_mode: u8,
    pub(super) order: &'static str,
    pub(super) ascending: bool,
    pub(super) cores: bool,
    pub(super) adjacent: usize,
    pub(super) combine: usize,
    pub(super) physical: bool,
    pub(super) hybrid: u8,
    pub(super) args: bool,
}

impl Deref for Options {
    type Target = Window;
    fn deref(&self) -> &Window {
        &self.windows[self.current]
    }
}
impl DerefMut for Options {
    fn deref_mut(&mut self) -> &mut Window {
        &mut self.windows[self.current]
    }
}

impl Window {
    pub(super) fn new(i: usize) -> Self {
        // First layout from suite/golden/batch.out. Breenix's alternate presets
        // group scheduling, memory and identity columns (top(1) §5).
        let (name, order, visible) = [
            (
                "Def",
                "%CPU",
                "PID USER PR NI VIRT RES SHR S %CPU %MEM TIME+ COMMAND",
            ),
            (
                "Job",
                "PID",
                "PID PPID PGRP SID TTY PR NI CLS nTH P S TIME+ COMMAND",
            ),
            (
                "Mem",
                "%MEM",
                "PID USER %MEM VIRT RES SHR CODE DATA SWAP nMaj COMMAND",
            ),
            (
                "Usr",
                "USER",
                "PID USER RUSER GROUP UID GID nFD %CPU TIME+ COMMAND",
            ),
        ][i];
        let mut layout: Vec<_> = visible.split_ascii_whitespace().collect();
        let hidden: BTreeSet<_> = fields().filter(|s| !layout.contains(s)).collect();
        layout.extend(fields().filter(|s| hidden.contains(s)));
        Self {
            name: name.as_bytes().to_vec(),
            fields: layout,
            hidden,
            order,
            adjacent: 1,
            combine: 1,
            // ANSI SGR indices per console_codes(4), Breenix palette.
            colors: [6, 3, 6, 2, 1],
            ..Self::default()
        }
    }
    pub(super) fn reset(&mut self) {
        self.off = false;
        self.active = false;
        self.limit = 0;
        self.filter = None;
        self.predicates.clear();
        self.column = 0;
        self.offset = 0;
        self.collapsed.clear();
        self.focus = None;
        self.combine = 1;
        self.search.clear();
        self.locate_next = None;
    }
    pub(super) fn visible(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.fields
            .iter()
            .copied()
            .filter(|f| !self.hidden.contains(f))
    }
    pub(super) fn style(&self, target: usize, line: Vec<u8>) -> Vec<u8> {
        if !self.color || self.colors[target] > 7 || line.is_empty() {
            return line;
        }
        [
            format!("\x1b[3{}m", self.colors[target]).into_bytes(),
            line,
            b"\x1b[m".to_vec(),
        ]
        .concat()
    }
    pub(super) fn move_sort(&mut self, key: u8) {
        let mut prev = None;
        let mut names = self.visible().filter(|name| !unavailable(name));
        while let Some(name) = names.next() {
            if name == self.order {
                let new = if key == b'<' { prev } else { names.next() };
                drop(names);
                if let Some(name) = new {
                    self.order = name;
                    self.forest = false;
                }
                return;
            }
            prev = Some(name);
        }
    }
}

// Targets are summary, messages, header, tasks and running tasks (§4e).
const TARGETS: &[u8] = b"SMHTX";
pub(super) struct Palette {
    target: usize,
    colors: [u8; 5],
    flags: [bool; 3],
}
impl Options {
    pub(super) fn cycle(&mut self, key: u8) {
        self.current = (self.current + if key == b'a' { 1 } else { 3 }) % 4;
    }
    pub(super) fn open_palette(&mut self) {
        self.palette = Some(Palette {
            target: 0,
            colors: self.colors,
            flags: [self.no_bold, self.reverse, self.color],
        });
    }
    pub(super) fn palette_key(&mut self, key: u8) {
        let mut state = self.palette.take().unwrap();
        match key {
            b'q' | 27 => {
                self.colors = state.colors;
                [self.no_bold, self.reverse, self.color] = state.flags;
                return;
            }
            b'\r' | b'\n' => return,
            b'a' | b'w' => {
                self.cycle(key);
                self.open_palette();
                return;
            }
            b'0'..=b'7' => self.colors[state.target] = key - b'0',
            b'@' => self.colors[state.target] = 8,
            b'B' => self.no_bold = !self.no_bold,
            b'b' => self.reverse = !self.reverse,
            b'z' => self.color = !self.color,
            _ => {
                if let Some(i) = TARGETS.iter().position(|&v| v == key) {
                    state.target = i;
                }
            }
        }
        self.palette = Some(state);
    }

    pub(super) fn palette_menu(&self) -> Vec<Vec<u8>> {
        let mut lines = vec![
            b"Colors: S summary, M message, H heading, T task, X running".to_vec(),
            b"0-7 select, @ clear, z color, b reverse, B bold, a/w window, Enter save, q undo"
                .to_vec(),
        ];
        for (i, key) in TARGETS.iter().enumerate() {
            let value = self.colors[i];
            let name = if value < 8 {
                char::from(b'0' + value)
            } else {
                '@'
            };
            let mark = if self.palette.as_ref().unwrap().target == i {
                '>'
            } else {
                ' '
            };
            lines.push(self.style(
                i,
                format!("{mark} {} {name}", char::from(*key)).into_bytes(),
            ));
        }
        lines
    }
    pub fn field_menu(&self) -> Vec<Vec<u8>> {
        let mut lines = vec![[
            self.name.as_slice(),
            b" sort ",
            self.order.as_bytes(),
            b" | Right move, Left place, d show, s sort, a/w window, q back",
        ]
        .concat()];
        for (i, &name) in self.fields.iter().enumerate() {
            let mark = if self.field_cursor == Some(i) {
                if self.moving {
                    '+'
                } else {
                    '>'
                }
            } else {
                ' '
            };
            let on = if self.hidden.contains(name) { ' ' } else { '*' };
            let note = if unavailable(name) {
                "unavailable"
            } else if self.order == name {
                "sort"
            } else {
                description(name)
            };
            lines.push(format!("{mark} {on} {name:10} {note}").into_bytes());
        }
        lines
    }
    pub(super) fn field_key(&mut self, key: u8) {
        let name = self.fields[self.field_cursor.unwrap()];
        match key {
            b'q' | 27 => {
                self.field_cursor = None;
                self.moving = false;
            }
            b'\n' | b'\r' => self.moving = false,
            b'd' | b' ' => {
                if !self.hidden.remove(name) {
                    self.hidden.insert(name);
                }
                self.column = 0;
            }
            b's' if !unavailable(name) => {
                self.order = name;
                self.ascending = false;
                self.forest = false;
            }
            b'a' | b'w' => {
                self.cycle(key);
                self.field_cursor = Some(0);
                self.moving = false;
            }
            _ => (),
        }
    }
    pub(super) fn navigate(&mut self, key: u8) {
        // ECMA-48 cursor keys and xterm page/home/end sequences.
        let key = match (key, self.parameter) {
            (b'~', 5) => b'P',
            (b'~', 6) => b'N',
            (b'~', 1 | 7) => b'H',
            (b'~', 4 | 8) => b'F',
            _ => key,
        };
        let page = self.page.max(1);
        if let Some(i) = self.field_cursor {
            let last = self.fields.len() - 1;
            let to = match key {
                b'A' => i.saturating_sub(1),
                b'B' => (i + 1).min(last),
                b'H' | b'P' => 0,
                b'F' | b'N' => last,
                b'C' | b'D' => {
                    self.moving = key == b'C';
                    return;
                }
                _ => return,
            };
            if self.moving {
                let name = self.fields.remove(i);
                self.fields.insert(to, name);
                self.column = 0;
            }
            self.field_cursor = Some(to);
        } else if let Some(view) = &mut self.inspect {
            view.navigate(key, page);
        } else if self.prompt.is_none() && self.palette.is_none() {
            match key {
                b'A' => self.offset = self.offset.saturating_sub(1),
                b'B' => self.offset = self.offset.saturating_add(1),
                b'P' => self.offset = self.offset.saturating_sub(page),
                b'N' => self.offset = self.offset.saturating_add(page),
                b'H' => {
                    self.offset = 0;
                    self.column = 0;
                    self.search.clear();
                }
                b'F' => {
                    self.offset = usize::MAX;
                    self.column = self.visible().count().saturating_sub(1);
                }
                b'C' => {
                    self.column = (self.column + 1).min(self.visible().count().saturating_sub(1))
                }
                b'D' => self.column = self.column.saturating_sub(1),
                b'Z' => self.element = self.element.wrapping_sub(1),
                _ => (),
            }
        }
    }
}

fn description(name: &str) -> &'static str {
    match name {
        "PID" => "task ID",
        "PPID" => "parent",
        "TGID" => "thread group",
        "PGRP" => "process group",
        "TPGID" => "foreground group",
        "SID" => "session",
        "TTY" => "terminal",
        "USER" | "UID" => "effective user",
        "RUSER" | "RUID" => "real user",
        "SUSER" | "SUID" => "saved user",
        "GROUP" | "GID" => "effective group",
        "SUPGRPS" | "SUPGIDS" => "additional groups",
        "PR" => "priority",
        "NI" => "nice",
        "CLS" => "scheduling policy",
        "nTH" => "threads",
        "P" => "last CPU",
        "S" => "state",
        "TIME" | "TIME+" => "CPU time",
        "%CPU" => "recent CPU",
        "%CUU" => "lifetime CPU",
        "%CUC" => "lifetime including children",
        "%MEM" => "resident percentage",
        "RES" | "RSS" => "resident memory",
        "VIRT" => "virtual memory",
        "SHR" => "shared pages",
        "SWAP" => "swapped out",
        "USED" => "resident plus swap",
        "CODE" => "program text",
        "DATA" => "data and stack",
        "USS" => "private pages",
        "PSS" => "proportional memory",
        "RSan" | "PSan" => "anonymous",
        "RSfd" | "PSfd" => "file backed",
        "RSsh" | "PSsh" => "shared anonymous",
        "RSlk" => "locked",
        "nMin" | "vMn" => "minor faults",
        "nMaj" | "vMj" => "major faults",
        "nDRT" => "obsolete dirty count",
        "nFD" => "open descriptors",
        "ioR" => "bytes read",
        "ioW" => "bytes written",
        "ioRop" => "read calls",
        "ioWop" => "write calls",
        "STARTED" => "time after boot",
        "ELAPSED" => "age",
        "EXE" => "executable path",
        "ENVIRON" => "environment",
        "COMMAND" => "program or arguments",
        "Flags" => "task flags",
        _ => "",
    }
}
