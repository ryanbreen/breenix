//! Get Info: an item's kind, size, place, dates, owner, group and permissions, shown in a
//! small window of its own (`bfiles --info PATH`), one for each item asked about. A folder's
//! size is added up on a thread, so a large folder or a slow share does not hold the window.

use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};

use libbui::layout::logical;
use libbui::widget::file_browser::format as fmt;
use libbui::widget::file_browser::icons::{self, Icon, Palette};
use libbui::widget::file_browser::{Entry, Kind};
use libbui::{drawing as shapes, text, Rect, Theme};
use libgfx::surface::Surface;

use super::open;
use super::trash::civil;

/// What Get Info shows.
pub struct Info {
    pub path: PathBuf,
    pub entry: Entry,
    pub kind: String,
    /// A folder's bytes and items, once added up.
    pub contents: Option<(u64, usize)>,
    pub modified: Option<i64>,
    pub changed: Option<i64>,
    pub accessed: Option<i64>,
    pub owner: String,
    pub group: String,
    pub mode: u32,
    pub link: Option<String>,
    pub error: Option<String>,
    adding: Option<Receiver<(u64, usize)>>,
}

impl Info {
    pub fn gather(path: &Path) -> Self {
        let name = path.file_name().map_or_else(|| path.as_os_str().as_bytes().to_vec(), |n| n.as_bytes().to_vec());
        let mut info = Info {
            path: path.to_path_buf(),
            entry: Entry::file(&name, 0),
            kind: String::new(),
            contents: None,
            modified: None,
            changed: None,
            accessed: None,
            owner: String::new(),
            group: String::new(),
            mode: 0,
            link: None,
            error: None,
            adding: None,
        };
        let link = path.symlink_metadata().ok().filter(|m| m.file_type().is_symlink());
        info.link = link.and_then(|_| std::fs::read_link(path).ok()).map(|t| t.to_string_lossy().into_owned());
        match std::fs::metadata(path).or_else(|_| path.symlink_metadata()) {
            Ok(m) => {
                info.entry = Entry {
                    name,
                    is_dir: m.is_dir(),
                    size: m.len(),
                    modified: Some(m.mtime()),
                    executable: m.mode() & 0o111 != 0,
                };
                info.modified = Some(m.mtime());
                info.changed = Some(m.ctime());
                info.accessed = Some(m.atime());
                info.owner = user_name(m.uid());
                info.group = group_name(m.gid());
                info.mode = m.mode();
                info.kind = if info.link.is_some() { "Alias".into() } else { open::describe(&info.entry).into() };
                if m.is_dir() {
                    let (tx, rx) = channel();
                    let p = path.to_path_buf();
                    let spawned = std::thread::Builder::new().name("folder-size".into()).spawn(move || {
                        let _ = tx.send(add_up(&p));
                    });
                    info.adding = spawned.ok().map(|_| rx);
                }
            }
            Err(e) => info.error = Some(e.to_string()),
        }
        info
    }

    /// Take in a folder's size if it has been added up; true when it changed.
    pub fn poll(&mut self) -> bool {
        let Some(rx) = &self.adding else { return false };
        match rx.try_recv() {
            Ok(v) => {
                self.contents = Some(v);
                self.adding = None;
                true
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => false,
            Err(_) => {
                self.adding = None;
                true
            }
        }
    }

    pub fn busy(&self) -> bool {
        self.adding.is_some()
    }

    pub fn name(&self) -> String {
        String::from_utf8_lossy(&self.entry.name).into_owned()
    }

    /// The size line: bytes for a file; bytes and items for a folder, once added up.
    pub fn size_line(&self) -> String {
        if self.entry.is_dir {
            match (self.contents, self.adding.is_some()) {
                (Some((bytes, items)), _) => {
                    let items = items.saturating_sub(1);
                    let things = if items == 1 { "1 item".to_string() } else { format!("{items} items") };
                    format!("{} on disk ({things})", String::from_utf8_lossy(&fmt::size(bytes)))
                }
                (None, true) => "Adding up\u{2026}".into(),
                (None, false) => "\u{2014}".into(),
            }
        } else {
            let bytes = self.entry.size;
            if bytes < 1000 {
                format!("{bytes} bytes")
            } else {
                format!("{} ({} bytes)", String::from_utf8_lossy(&fmt::size(bytes)), grouped(bytes))
            }
        }
    }
}

/// `n` with thousands separated by commas.
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The bytes and items under `p`, not following links.
fn add_up(p: &Path) -> (u64, usize) {
    let Ok(m) = p.symlink_metadata() else { return (0, 0) };
    if !m.is_dir() {
        return (m.len(), 1);
    }
    let mut total = (0, 1);
    if let Ok(d) = std::fs::read_dir(p) {
        for e in d.flatten() {
            let (b, n) = add_up(&e.path());
            total.0 += b;
            total.1 += n;
        }
    }
    total
}

/// The name for a user or group number from a passwd-format file, or the number.
fn lookup(file: &str, id: u32) -> String {
    let text = std::fs::read(file).unwrap_or_default();
    text.split(|&b| b == b'\n')
        .find_map(|line| {
            let mut f = line.split(|&b| b == b':');
            let name = f.next()?;
            let _ = f.next()?;
            let n: u32 = std::str::from_utf8(f.next()?).ok()?.parse().ok()?;
            (n == id && !name.is_empty()).then(|| String::from_utf8_lossy(name).into_owned())
        })
        .unwrap_or_else(|| id.to_string())
}

pub fn user_name(uid: u32) -> String {
    lookup("/etc/passwd", uid)
}

pub fn group_name(gid: u32) -> String {
    lookup("/etc/group", gid)
}

/// `rwxr-xr-x` for the low nine bits, with the set-ID and sticky bits as s and t.
pub fn mode_string(mode: u32) -> String {
    let mut s = String::new();
    for (shift, special, mark) in [(6, 0o4000, 's'), (3, 0o2000, 's'), (0, 0o1000, 't')] {
        let bits = mode >> shift & 7;
        s.push(if bits & 4 != 0 { 'r' } else { '-' });
        s.push(if bits & 2 != 0 { 'w' } else { '-' });
        let x = bits & 1 != 0;
        s.push(match (mode & special != 0, x) {
            (true, true) => mark,
            (true, false) => mark.to_ascii_uppercase(),
            (false, true) => 'x',
            (false, false) => '-',
        });
    }
    s
}

/// One class's access in words.
pub fn access(bits: u32) -> &'static str {
    match (bits & 4 != 0, bits & 2 != 0) {
        (true, true) => "Read & Write",
        (true, false) => "Read only",
        (false, true) => "Write only",
        (false, false) => "No access",
    }
}

/// A date as Get Info shows it: "Tuesday, December 22, 2026 at 3:42 PM" (`offset` gives the
/// seconds east of UTC at a time).
pub fn long_date(secs: i64, offset: fn(i64) -> i64) -> String {
    const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
    const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    let local = secs + offset(secs);
    let days = local.div_euclid(86_400);
    let (y, m, d) = civil(days);
    let s = local.rem_euclid(86_400);
    let (h, min) = (s / 3600, s / 60 % 60);
    let (h12, half) = (if h % 12 == 0 { 12 } else { h % 12 }, if h < 12 { "AM" } else { "PM" });
    format!("{}, {} {d}, {y} at {h12}:{min:02} {half}", DAYS[(days + 4).rem_euclid(7) as usize], MONTHS[m as usize - 1])
}

/// The Get Info window's logical width.
pub const WIDTH: i32 = 380;

/// The logical height `draw` fills for `info`: the heading, the detail rows, the permissions
/// table and the mode row, with the outer padding below.
pub fn height(info: &Info, theme: &Theme) -> i32 {
    let t = theme;
    let heading = t.space.xl + 48 + t.space.l + 1 + t.space.l;
    if info.error.is_some() {
        return heading + 22 + t.space.xl;
    }
    let rows = if info.link.is_some() { 7 } else { 6 };
    let table = t.space.m + 1 + t.space.l + 18 + t.space.s + 4 * 26 + t.space.m;
    heading + rows * 22 + table + 22 + t.space.xl
}

/// Draw `info` filling a `WIDTH` by `height(info)` logical window.
pub fn draw(fb: &mut Surface, info: &Info, offset: fn(i64) -> i64, theme: &Theme) {
    let t = theme;
    let (w, h) = (logical(fb.width(), fb.ui_scale()), logical(fb.height(), fb.ui_scale()));
    shapes::fill_rect(fb, 0, 0, w, h, t.panel_bg);
    let palette = Palette::of(t);
    let pad = t.space.xl;

    // The heading: a large icon, the name, and the kind and size under it.
    let icon = 48;
    let kind = if info.link.is_some() { Kind::Other } else { info.entry.kind() };
    icons::draw(fb, Icon::of(kind, false), pad, pad, icon, &palette);
    let tx = pad + icon + t.space.l;
    let name_row = Rect::new(tx, pad + 2, w - tx - pad, 24);
    let name = fit(info.name().as_bytes(), name_row.w, t.text.title, t);
    text::draw_label_at(fb, &name, tx, &name_row, t.text.title, t.text_primary, t);
    let sub = if info.error.is_some() { "Can\u{2019}t read this item".to_string() } else { format!("{} \u{2014} {}", info.kind, short_size(info)) };
    let sub_row = Rect::new(tx, pad + 28, w - tx - pad, 18);
    text::draw_label_at(fb, &fit(sub.as_bytes(), sub_row.w, t.text.small, t), tx, &sub_row, t.text.small, t.text_secondary, t);

    let mut y = pad + icon + t.space.l;
    shapes::fill_rect(fb, pad, y, w - 2 * pad, 1, t.separator);
    y += t.space.l;

    let label_w = 96;
    let value_x = pad + label_w + t.space.m;
    let row_h = 22;
    let row = |fb: &mut Surface, y: &mut i32, label: &str, value: &str| {
        let r = Rect::new(pad, *y, label_w, row_h);
        let lw = text::text_width_at(label.as_bytes(), t.text.small, t);
        text::draw_label_at(fb, label.as_bytes(), r.right() - lw, &r, t.text.small, t.text_secondary, t);
        let v = Rect::new(value_x, *y, w - value_x - pad, row_h);
        text::draw_label_at(fb, &fit(value.as_bytes(), v.w, t.text.small, t), value_x, &v, t.text.small, t.text_primary, t);
        *y += row_h;
    };

    if let Some(e) = &info.error {
        row(fb, &mut y, "Problem", e);
        return;
    }
    let date = |s: Option<i64>| s.map_or_else(|| "\u{2014}".to_string(), |s| long_date(s, offset));
    row(fb, &mut y, "Kind", &info.kind);
    row(fb, &mut y, "Size", &info.size_line());
    let place = info.path.parent().map_or_else(|| "/".to_string(), |p| p.to_string_lossy().into_owned());
    row(fb, &mut y, "Where", &place);
    if let Some(target) = &info.link {
        row(fb, &mut y, "Original", target);
    }
    row(fb, &mut y, "Modified", &date(info.modified));
    row(fb, &mut y, "Changed", &date(info.changed));
    row(fb, &mut y, "Last opened", &date(info.accessed));

    y += t.space.m;
    shapes::fill_rect(fb, pad, y, w - 2 * pad, 1, t.separator);
    y += t.space.l;
    let heading = Rect::new(pad, y, w - 2 * pad, 18);
    text::draw_label_at(fb, b"Sharing & Permissions", pad, &heading, t.text.small, t.text_primary, t);
    y += 18 + t.space.s;

    // The three classes as a small table on a rounded group.
    let rows: [(String, &str); 3] = [
        (format!("{} (owner)", info.owner), access(info.mode >> 6 & 7)),
        (format!("{} (group)", info.group), access(info.mode >> 3 & 7)),
        ("everyone".to_string(), access(info.mode & 7)),
    ];
    let table = Rect::new(pad, y, w - 2 * pad, rows.len() as i32 * 26 + 26);
    shapes::rounded_rect(fb, table.x, table.y, table.w, table.h, t.radius.max(4), icons::mix(t.panel_bg, t.text_primary, 10));
    let head = Rect::new(table.x + t.space.m, table.y, table.w - 2 * t.space.m, 26);
    text::draw_label_at(fb, b"Name", head.x, &head, t.text.caption, t.text_secondary, t);
    let pw = text::text_width_at(b"Privilege", t.text.caption, t);
    text::draw_label_at(fb, b"Privilege", head.right() - pw, &head, t.text.caption, t.text_secondary, t);
    for (i, (who, what)) in rows.iter().enumerate() {
        let r = Rect::new(head.x, table.y + 26 + i as i32 * 26, head.w, 26);
        shapes::fill_rect(fb, table.x, r.y, table.w, 1, icons::mix(t.panel_bg, t.text_primary, 22));
        text::draw_label_at(fb, &fit(who.as_bytes(), r.w - 120, t.text.small, t), r.x, &r, t.text.small, t.text_primary, t);
        let ww = text::text_width_at(what.as_bytes(), t.text.small, t);
        text::draw_label_at(fb, what.as_bytes(), r.right() - ww, &r, t.text.small, t.text_primary, t);
    }
    y = table.bottom() + t.space.m;
    let mode = format!("{}{}  ({:o})", if info.entry.is_dir { 'd' } else { '-' }, mode_string(info.mode), info.mode & 0o7777);
    row(fb, &mut y, "Mode", &mode);
}

fn short_size(info: &Info) -> String {
    if info.entry.is_dir {
        match info.contents {
            Some((bytes, _)) => String::from_utf8_lossy(&fmt::size(bytes)).into_owned(),
            None => "Adding up\u{2026}".into(),
        }
    } else {
        String::from_utf8_lossy(&fmt::size(info.entry.size)).into_owned()
    }
}

/// `label` cut with an ellipsis to fit `width` at `size`.
pub fn fit(label: &[u8], width: i32, size: f32, theme: &Theme) -> Vec<u8> {
    if text::text_width_at(label, size, theme) <= width {
        return label.to_vec();
    }
    let s = String::from_utf8_lossy(label);
    let mut chars: Vec<char> = s.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let mut cut: String = chars.iter().collect();
        cut.push('\u{2026}');
        if text::text_width_at(cut.as_bytes(), size, theme) <= width {
            return cut.into_bytes();
        }
    }
    Vec::new()
}
