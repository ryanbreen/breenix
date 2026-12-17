//! top(1) §§4a, 4d, 6b. Pause for Inspect, keep sampling for bottom windows.
use super::{clip, fields::Process, Options, Prompt};
use bu_proc::Proc;
use std::{
    ffi::OsStr,
    fs, io,
    os::unix::ffi::OsStrExt,
    process::{Command, Stdio},
};

pub(super) struct Inspect {
    pid: i32,
    index: usize,
    open: bool,
    source: bool,
    data: Option<Vec<Vec<u8>>>,
    row: usize,
    col: usize,
    search: Vec<u8>,
}
impl Inspect {
    pub(super) fn new(pid: i32) -> Self {
        Self {
            pid,
            index: 0,
            open: false,
            source: false,
            data: None,
            row: 0,
            col: 0,
            search: Vec::new(),
        }
    }
    pub(super) fn navigate(&mut self, key: u8, page: usize) {
        if !self.open {
            match key {
                b'A' | b'D' => self.index = self.index.saturating_sub(1),
                b'B' | b'C' => self.index = self.index.saturating_add(1),
                _ => (),
            }
            return;
        }
        match key {
            b'A' => self.row = self.row.saturating_sub(1),
            b'B' => self.row = self.row.saturating_add(1),
            b'D' => self.col = self.col.saturating_sub(1),
            b'C' => self.col = self.col.saturating_add(1),
            b'H' => {
                self.row = 0;
                self.col = 0;
            }
            b'F' => self.row = usize::MAX,
            b'P' => self.row = self.row.saturating_sub(page),
            b'N' => self.row = self.row.saturating_add(page),
            _ => (),
        }
    }
    pub(super) fn find(&mut self, term: Vec<u8>) {
        if !term.is_empty() {
            self.search = term;
            self.row = 0;
        }
        if self.search.is_empty() {
            return;
        }
        if let Some(data) = &self.data {
            if let Some((n, _)) = data
                .iter()
                .enumerate()
                .skip(self.row)
                .find(|(_, row)| row.windows(self.search.len()).any(|w| w == self.search))
            {
                self.row = n;
            }
        }
    }
}

// File and pipe entries are opened only after explicit selection.
fn read_entry(
    root: &Proc,
    pid: i32,
    entry: &[u8],
    restricted: bool,
    replay: bool,
) -> io::Result<Vec<u8>> {
    let mut fields = entry.splitn(3, |&b| b == b'\t');
    let kind = fields.next();
    let mut raw = fields.nth(1).ok_or(io::ErrorKind::InvalidInput)?;
    let mut bytes = Vec::new();
    while let Some(i) = raw.windows(2).position(|s| s == b"%d") {
        bytes.extend(&raw[..i]);
        bytes.extend(pid.to_string().bytes());
        raw = &raw[i + 2..];
    }
    bytes.extend(raw);
    if kind == Some(b"pipe") {
        if restricted || replay {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut command = Command::new("/bin/sh");
        command
            .arg("-c")
            .arg(OsStr::from_bytes(&bytes))
            .stdin(Stdio::null());
        // top(1) §6b: Ctrl-C ends the pipe, leaving its output in Inspect.
        // A caught action resets on exec, whereas SIG_IGN would also
        // disable Ctrl-C in the shell. Restore the terminal handler on error too.
        #[cfg(target_os = "breenix")]
        let out = {
            use bu_sys::signal::{sigaction, Sigaction, SIGINT};
            extern "C" fn interrupted(_: i32) {}
            let mut saved = Sigaction::default();
            sigaction(SIGINT, Some(&Sigaction::new(interrupted)), Some(&mut saved))
                .map_err(|e| io::Error::other(bu_sys::errno_name(&e)))?;
            let result = command.output();
            sigaction(SIGINT, Some(&saved), None)
                .map_err(|e| io::Error::other(bu_sys::errno_name(&e)))?;
            result?
        };
        #[cfg(not(target_os = "breenix"))]
        let out = command.output()?;
        return Ok([out.stdout, out.stderr].concat());
    }
    if let Some(name) = bytes.strip_prefix(b"/proc/") {
        return fs::read(root.procfs().join(OsStr::from_bytes(name)));
    }
    if replay {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    fs::read(OsStr::from_bytes(&bytes))
}

impl Options {
    pub fn paused(&self) -> bool {
        self.prompt.is_some()
            || self.help_page
            || self.field_cursor.is_some()
            || self.palette.is_some()
            || self.inspect.is_some()
    }
    pub fn message(&mut self, bytes: Vec<u8>, width: usize) -> Vec<u8> {
        if self.messages.len() == 10 {
            self.messages.remove(0);
        }
        self.messages.push(bytes.clone());
        self.style(1, clip(&bytes, width))
    }
    pub(super) fn inspect_key(&mut self, key: u8) {
        let page = self.page.max(1);
        let view = self.inspect.as_mut().unwrap();
        match key {
            b'q' | 27 if view.open => {
                view.open = false;
                view.data = None;
                view.search.clear();
                view.row = 0;
                view.col = 0;
            }
            b'q' | 27 => self.inspect = None,
            b'\n' | b'\r' => view.open = true,
            b'=' => view.source = !view.source,
            b'/' | b'L' if view.open => self.prompt = Some(Prompt::Find),
            b'n' | b'&' if view.open => {
                view.row = view.row.saturating_add(1);
                view.find(Vec::new());
            }
            b' ' => view.navigate(b'N', page),
            b'b' => view.navigate(b'P', page),
            b'g' => view.navigate(b'H', page),
            b'G' => view.navigate(b'F', page),
            _ => (),
        }
    }
    pub(super) fn inspect_lines(&mut self, p: &Proc, width: usize, height: usize) -> Vec<Vec<u8>> {
        let view = self.inspect.as_mut().unwrap();
        self.page = height.saturating_sub(2);
        let mut entries = vec![
            b"file\tStatus\t/proc/%d/status".as_slice(),
            b"file\tMappings\t/proc/%d/maps",
            b"file\tI/O\t/proc/%d/io",
        ];
        entries.extend(self.entries.iter().map(Vec::as_slice));
        view.index = view.index.min(entries.len() - 1);
        let selected = entries[view.index];
        let mut lines = vec![
            clip(
                format!(
                    "Inspect PID {} | arrows, Enter open, / find, q back",
                    view.pid
                )
                .as_bytes(),
                width,
            ),
            Vec::new(),
        ];
        if view.open {
            if view.source {
                lines[0] = clip(selected, width);
            }
            let pid = view.pid;
            if view.data.is_none() {
                let bytes = read_entry(p, pid, selected, self.secure, self.readonly)
                    .unwrap_or_else(|e| e.to_string().into_bytes());
                view.data = Some(
                    bytes
                        .split(|&b| b == b'\n' || b == 0)
                        .map(<[u8]>::to_vec)
                        .collect(),
                );
                // Input may have supplied a search before the first redraw.
                view.find(Vec::new());
            }
            let data = view.data.as_ref().unwrap();
            view.row = view.row.min(data.len().saturating_sub(1));
            for line in data.iter().skip(view.row).take(self.page) {
                let start = bu_locale::units(line)
                    .take(view.col)
                    .map(|(_, b)| b.len())
                    .sum::<usize>();
                lines.push(clip(&line[start..], width));
            }
        } else {
            for (i, entry) in entries
                .iter()
                .enumerate()
                .skip(view.index.saturating_sub(self.page.saturating_sub(1)))
            {
                let mark = if i == view.index { b"> " } else { b"  " };
                let label = entry.split(|&b| b == b'\t').nth(1).unwrap_or_default();
                lines.push(clip(&[mark.as_slice(), label].concat(), width));
            }
        }
        lines
    }

    pub(super) fn bottom(
        &mut self,
        p: &Proc,
        proc: Option<&Process>,
        key: u8,
        width: usize,
        height: usize,
    ) -> Vec<Vec<u8>> {
        let (title, data) = match key {
            12 => ("Messages", self.messages.clone()),
            15 => ("Filters", self.predicates.iter().map(|f| f.raw()).collect()),
            11 => ("Command", proc.map(|r| r.args.clone()).unwrap_or_default()),
            14 => (
                "Environment",
                proc.map(|r| r.environ(p).to_vec()).unwrap_or_default(),
            ),
            21 => (
                "Groups",
                proc.map(|r| {
                    r.bytes(p, "SUPGRPS")
                        .split(|&b| b == b',')
                        .filter(|s| !s.is_empty())
                        .map(<[u8]>::to_vec)
                        .collect()
                })
                .unwrap_or_default(),
            ),
            1 => ("Capabilities", Vec::new()),
            7 => ("Control groups", Vec::new()),
            _ => ("Namespaces", Vec::new()),
        };
        if data.is_empty() {
            return vec![clip(format!("{title}: -").as_bytes(), width)];
        }
        self.element = if self.element == usize::MAX {
            data.len() - 1
        } else {
            self.element % data.len()
        };
        // Reserve up to a third of the Breenix display for the panel.
        let room = (height / 3).max(1);
        let start = self.element.saturating_sub(room - 1);
        let mut lines = vec![clip(title.as_bytes(), width)];
        for (i, item) in data.iter().enumerate().skip(start).take(room) {
            let line = clip(item, width);
            lines.push(if i == self.element {
                [b"\x1b[7m".as_slice(), &line, b"\x1b[m"].concat()
            } else {
                line
            });
        }
        lines
    }
}
