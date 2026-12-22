//! The browser's picture and its semantic tree.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use libgfx::color::Color;
use libgfx::surface::Surface as FrameBuf;

use super::icons::{self, mix, Icon, Palette};
use super::model::{Column, Listing, RowKind};
use super::{format as fmt, path, FileBrowser, Hover, PlaceIcon};
use crate::drawing as shapes;
use crate::rect::Rect;
use crate::text;
use crate::theme::Theme;
use crate::tree::{Flag, Node, Role};

/// `label` as the look's font can draw it: the bitmap font has only ASCII, so the few other
/// characters the browser writes become their ASCII spellings there.
fn plain(label: &[u8], theme: &Theme) -> Vec<u8> {
    if !theme.use_bitmap_font || label.is_ascii() {
        return label.to_vec();
    }
    let mut s = String::from_utf8_lossy(label).into_owned();
    for (from, to) in [("\u{2026}", "..."), ("\u{2014}", "--"), ("\u{2019}", "'"), ("\u{b7}", "-"), ("\u{2191}", "Up"), ("\u{2193}", "Down")] {
        s = s.replace(from, to);
    }
    s.into_bytes()
}

/// Draw `label` left-aligned at `x`, centred on `rect`'s middle row.
fn put(fb: &mut FrameBuf, label: &[u8], x: i32, rect: &Rect, size: f32, color: Color, theme: &Theme) {
    text::draw_label_at(fb, &plain(label, theme), x, rect, size, color, theme);
}

/// `text` cut to `width` logical units at `size`, ending in an ellipsis when cut.
pub(super) fn fit(label: &[u8], width: i32, size: f32, theme: &Theme) -> Vec<u8> {
    if width <= 0 {
        return Vec::new();
    }
    let label = &plain(label, theme)[..];
    if text::text_width_at(label, size, theme) <= width {
        return label.to_vec();
    }
    let s = String::from_utf8_lossy(label);
    let ends: Vec<usize> = s.char_indices().map(|(i, _)| i).skip(1).chain([s.len()]).collect();
    let (mut lo, mut hi) = (0usize, ends.len());
    let dots = plain("\u{2026}".as_bytes(), theme);
    let with = |n: usize| {
        let mut v = s.as_bytes()[..if n == 0 { 0 } else { ends[n - 1] }].to_vec();
        v.extend_from_slice(&dots);
        v
    };
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if text::text_width_at(&with(mid), size, theme) <= width { lo = mid } else { hi = mid - 1 }
    }
    with(lo)
}

fn hline(fb: &mut FrameBuf, x: i32, y: i32, w: i32, c: Color) {
    shapes::fill_rect(fb, x, y, w, 1, c);
}

fn round(fb: &mut FrameBuf, r: Rect, radius: i32, c: Color) {
    if radius <= 0 {
        shapes::fill_rect(fb, r.x, r.y, r.w, r.h, c);
    } else {
        shapes::rounded_rect(fb, r.x, r.y, r.w, r.h, radius, c);
    }
}

pub(super) fn draw(b: &FileBrowser, fb: &mut FrameBuf, theme: &Theme) {
    let l = &b.layout;
    let palette = Palette::of(theme);
    let body = theme.text.body;
    let small = theme.text.small;
    shapes::fill_rect(fb, b.rect.x, b.rect.y, b.rect.w, b.rect.h, theme.panel_bg);

    // Sidebar.
    let side = l.sidebar;
    if side.w > 0 {
        shapes::fill_rect(fb, side.x, side.y, side.w, side.h, theme.sidebar.back);
        shapes::fill_rect(fb, side.right() - 1, side.y, 1, side.h, theme.separator);
        let heading = Rect::new(side.x + theme.space.l, side.y + theme.space.l, side.w, 16);
        put(fb, b"Places", heading.x, &heading, theme.text.caption, theme.text_secondary, theme);
        let current = b
            .places
            .iter()
            .enumerate()
            .filter(|(_, p)| path::within(&b.root, &p.path))
            .max_by_key(|(_, p)| p.path.len())
            .map(|(i, _)| i);
        for (i, (r, place)) in b.place_rects().into_iter().zip(&b.places).enumerate() {
            if current == Some(i) {
                round(fb, r, theme.radius, theme.selected_soft);
            } else if b.hover == Hover::Place(i) {
                round(fb, r, theme.radius, mix(theme.sidebar.back, theme.text_primary, 16));
            }
            let icon = match place.icon {
                PlaceIcon::Home => Icon::Home,
                PlaceIcon::Shared => Icon::Shared,
                PlaceIcon::Computer => Icon::Computer,
                PlaceIcon::Folder => Icon::Folder,
                PlaceIcon::Trash => Icon::Trash,
            };
            let x = r.x + theme.space.m;
            icons::draw(fb, icon, x, r.y + (r.h - l.icon) / 2, l.icon, &palette);
            let tx = x + l.icon + theme.space.m;
            let name = fit(&place.name, r.right() - tx - theme.space.s, body, theme);
            put(fb, &name, tx, &r, body, theme.text_primary, theme);
        }
    }

    // Path bar.
    let bar = l.bar;
    let parts = path::parts(&b.root);
    let rects = b.part_rects();
    for (k, (r, i)) in rects.iter().enumerate() {
        let last = *i + 1 == parts.len();
        if b.hover == Hover::Part(*i) && !last {
            round(fb, *r, theme.radius, theme.widget_bg_hover);
        }
        let mut x = r.x + theme.space.m;
        let icon = if *i == 0 { Some(Icon::Computer) } else if b.is_home(*i) { Some(Icon::Home) } else { None };
        if let Some(icon) = icon {
            icons::draw(fb, icon, x, r.y + (r.h - l.icon) / 2, l.icon, &palette);
            x += l.icon + theme.space.s;
        }
        let label: &[u8] = if *i == 0 { b"Computer" } else { parts[*i].0 };
        let label = fit(label, r.right() - x - theme.space.s, body, theme);
        let color = if last { theme.text_primary } else { theme.text_secondary };
        put(fb, &label, x, r, body, color, theme);
        if k + 1 < rects.len() {
            icons::draw(fb, Icon::Chevron, r.right() + 1, r.y + (r.h - 12) / 2, 12, &palette);
        }
    }
    hline(fb, bar.x, bar.bottom() - 1, bar.w, theme.separator);

    // Column headings.
    let header = l.header;
    let (name_col, size_col, date_col) = b.columns();
    let sort = b.model.sort;
    for (col, r, label, right) in [
        (Column::Name, name_col, &b"Name"[..], false),
        (Column::Size, size_col, &b"Size"[..], true),
        (Column::Modified, date_col, &b"Modified"[..], false),
    ] {
        if r.w <= 0 {
            continue;
        }
        let cell = Rect::new(r.x, header.y, r.w, header.h);
        if b.hover == Hover::Column(col) {
            shapes::fill_rect(fb, cell.x, cell.y, cell.w, cell.h, mix(theme.panel_bg, theme.text_primary, 10));
        }
        let active = sort.column == col;
        let color = if active { theme.text_primary } else { theme.text_secondary };
        let w = text::text_width_at(label, small, theme);
        let mark = 12;
        let x = if right { cell.right() - theme.space.m - w } else if col == Column::Name { cell.x + theme.space.m + l.indent } else { cell.x };
        put(fb, label, x, &cell, small, color, theme);
        if active {
            let icon = if sort.ascending { Icon::SortUp } else { Icon::SortDown };
            let mx = if right { x - mark - theme.space.xs } else { x + w + theme.space.xs };
            icons::draw(fb, icon, mx, cell.y + (cell.h - mark) / 2, mark, &palette);
        }
        if col != Column::Name {
            shapes::fill_rect(fb, cell.x - theme.space.l / 2 - 1, cell.y + 5, 1, cell.h - 10, theme.separator);
        }
    }
    hline(fb, header.x, header.bottom() - 1, header.w, theme.separator);

    // Rows.
    let list = l.list;
    shapes::push_clip(fb, libgfx::surface::Rect::new(list.x, list.y, list.w, list.h));
    let first_row = (b.scroll / l.row_h.max(1)) as usize;
    let shown = (list.h / l.row_h.max(1)) as usize + 2;
    let selection_back = if b.focused { theme.selected_focus } else { theme.selected_soft };
    let scrolls = b.content_h() > list.h;
    let inset = theme.space.s;
    for row in first_row..(first_row + shown).min(b.model.rows.len()) {
        let r = b.row_rect(row);
        let info = b.model.rows[row];
        let tx = |depth: usize| r.x + theme.space.m + depth as i32 * l.indent + l.icon + 2;
        let band = Rect::new(r.x + inset, r.y, r.w - 2 * inset - if scrolls { 8 } else { 0 }, r.h);
        match info.kind {
            RowKind::Loading => {
                let label = b"Loading\xe2\x80\xa6";
                put(fb, label, tx(info.depth) + theme.space.s, &r, small, theme.text_secondary, theme);
                continue;
            }
            RowKind::Empty => {
                put(fb, b"Empty", tx(info.depth) + theme.space.s, &r, small, theme.text_secondary, theme);
                continue;
            }
            RowKind::Failed => {
                let message = match b.model.folder_listing(info.folder) {
                    Listing::Failed(m) => m.as_slice(),
                    _ => &b""[..],
                };
                let x = tx(info.depth);
                icons::draw(fb, Icon::Error, x, r.y + (r.h - 14) / 2, 14, &palette);
                let mut line = b"Can\xe2\x80\x99t open this folder: ".to_vec();
                line.extend_from_slice(message);
                let line = fit(&line, band.right() - x - 20 - theme.space.m, small, theme);
                put(fb, &line, x + 14 + theme.space.s, &r, small, mix(palette.error, theme.text_primary, 90), theme);
                continue;
            }
            RowKind::Entry(_) => {}
        }
        let Some(entry) = b.model.entry(&info) else { continue };
        let full = path::join(b.model.folder_path(info.folder), &entry.name);
        let selected = b.selection.contains(&full);
        if selected {
            // Neighbouring selected rows join into one block: square where they meet.
            round(fb, band, theme.radius, selection_back);
            let r2 = theme.radius.max(0);
            if b.row_selected(row.wrapping_sub(1)) {
                shapes::fill_rect(fb, band.x, band.y, band.w, r2, selection_back);
            }
            if b.row_selected(row + 1) {
                shapes::fill_rect(fb, band.x, band.bottom() - r2, band.w, r2, selection_back);
            }
        } else if b.hover == Hover::Row(row) {
            round(fb, band, theme.radius, mix(theme.panel_bg, theme.text_primary, 14));
        }
        let allowed = b.allowed(entry);
        let ink = if selected && b.focused { theme.text_active } else { theme.text_primary };
        let ink = if allowed { ink } else { mix(theme.text_primary, theme.panel_bg, 140) };
        let quiet = if selected && b.focused { mix(theme.text_active, selection_back, 60) } else { theme.text_secondary };
        let quiet = if allowed { quiet } else { mix(theme.text_secondary, theme.panel_bg, 120) };
        let dot = if allowed { palette } else { palette.faded(theme.panel_bg, 140) };
        let d = b.disclosure(row);
        let mark_palette = if selected && b.focused { Palette { mark: quiet, ..dot } } else { dot };
        let expanded = entry.is_dir && b.model.is_expanded(&full);
        if entry.is_dir {
            let icon = if expanded { Icon::Opened } else { Icon::Closed };
            icons::draw(fb, icon, d.x + 2, r.y + (r.h - l.icon) / 2, l.icon, &mark_palette);
        }
        let ix = d.right();
        icons::draw(fb, Icon::of(entry.kind(), expanded), ix, r.y + (r.h - l.icon) / 2, l.icon, &dot);
        let nx = ix + l.icon + theme.space.s * 2;
        if b.rename.as_ref().is_some_and(|rn| rn.path == full) {
            continue;
        }
        let name = fit(&entry.name, name_col.right() - nx, body, theme);
        put(fb, &name, nx, &r, body, ink, theme);
        if size_col.w > 0 {
            let s = if entry.is_dir { "\u{2014}".as_bytes().to_vec() } else { fmt::size(entry.size) };
            let w = text::text_width_at(&s, small, theme);
            put(fb, &s, size_col.right() - theme.space.m - w, &r, small, quiet, theme);
        }
        if date_col.w > 0 {
            let s = match entry.modified {
                Some(t) => fmt::modified(t, b.clock.0, b.clock.1),
                None => "\u{2014}".as_bytes().to_vec(),
            };
            let s = fit(&s, date_col.w - if scrolls { 12 } else { 0 }, small, theme);
            put(fb, &s, date_col.x, &r, small, quiet, theme);
        }
    }
    let loaded_empty = b.model.rows.is_empty() && matches!(b.model.listing(&b.root), Some(Listing::Loaded(_)));
    if loaded_empty {
        let r = Rect::new(list.x, list.y + list.h / 3, list.w, 20);
        text::draw_label(fb, b"This folder is empty", &r, body, theme.text_secondary, theme);
    }
    if let Some(rn) = &b.rename {
        shapes::fill_rect(fb, rn.field.rect.x, rn.field.rect.y, rn.field.rect.w, rn.field.rect.h, theme.panel_bg);
        rn.field.draw(fb, theme);
    }
    // The scroll thumb, over the rows' right edge.
    if scrolls {
        let t = b.thumb();
        let live = b.thumb_drag.is_some() || b.hover == Hover::Thumb;
        let w = if live { 8 } else { 6 };
        let color = if live { theme.scroll_thumb_active } else { theme.scroll_thumb };
        let r = Rect::new(t.right() - w - 3, t.y + 3, w, t.h - 6);
        round(fb, r, w / 2, color);
    }
    fb.pop_clip();

    if b.goto.is_some() {
        draw_goto(b, fb, theme, &palette);
    }
}

fn draw_goto(b: &FileBrowser, fb: &mut FrameBuf, theme: &Theme, palette: &Palette) {
    let Some(g) = &b.goto else { return };
    let panel = b.goto_panel();
    let group = &theme.group;
    for k in (1..=3).rev() {
        let spread = Rect::new(panel.x - k, panel.y - k + 2, panel.w + 2 * k, panel.h + 2 * k);
        round(fb, spread, group.radius + k, mix(theme.panel_bg, group.shadow, (255 / (k + 1)) as u8));
    }
    round(fb, panel, group.radius, group.edge);
    round(fb, panel.inset(1), (group.radius - 1).max(0), group.back);
    let title = Rect::new(panel.x + theme.space.l, panel.y + theme.space.l, panel.w, 18);
    put(fb, b"Go to folder", title.x, &title, theme.text.heading, theme.text_primary, theme);
    g.field.draw(fb, theme);
    if g.field.text().is_empty() {
        let f = g.field.rect;
        put(fb, b"~/Pictures, /mnt/shared, or a path from here", f.x + 5, &f, theme.text.body, mix(theme.text_secondary, group.back, 70), theme);
    }
    let field = g.field.rect;
    let line = Rect::new(panel.x + theme.space.l, field.bottom() + theme.space.m, panel.w - 2 * theme.space.l, 16);
    match &g.error {
        Some(e) => {
            let e = fit(e, line.w, theme.text.small, theme);
            put(fb, &e, line.x, &line, theme.text.small, mix(palette.error, theme.text_primary, 90), theme);
        }
        None if g.waiting.is_some() => {
            let mut hint = b"Reading ".to_vec();
            hint.extend_from_slice(g.waiting.as_ref().map_or(&b""[..], |(d, _)| d));
            hint.extend_from_slice("\u{2026}".as_bytes());
            let hint = fit(&hint, line.w, theme.text.small, theme);
            put(fb, &hint, line.x, &line, theme.text.small, theme.text_secondary, theme);
        }
        None => {
            let hint: &[u8] = if g.choices.is_empty() {
                b"Tab completes \xc2\xb7 Return goes there \xc2\xb7 Esc closes"
            } else {
                b"\xe2\x86\x91\xe2\x86\x93 choose \xc2\xb7 Return takes it \xc2\xb7 Esc hides the list"
            };
            put(fb, hint, line.x, &line, theme.text.small, theme.text_secondary, theme);
        }
    }
    for (i, choice) in g.choices.iter().take(8).enumerate() {
        let r = b.choice_rect(&panel, i);
        let picked = g.picked == Some(i);
        if picked {
            round(fb, r, theme.radius, theme.selected_focus);
        } else if b.hover == Hover::Choice(i) {
            round(fb, r, theme.radius, mix(group.back, theme.text_primary, 14));
        }
        let dir = choice.ends_with(b"/");
        let name = if dir { &choice[..choice.len() - 1] } else { &choice[..] };
        let kind = super::Entry { is_dir: dir, ..super::Entry::file(name, 0) }.kind();
        let x = r.x + theme.space.m;
        icons::draw(fb, Icon::of(kind, false), x, r.y + (r.h - 16) / 2, 16, palette);
        let ink = if picked { theme.text_active } else { theme.text_primary };
        let label = fit(name, r.right() - x - 24 - theme.space.m, theme.text.body, theme);
        put(fb, &label, x + 16 + theme.space.m, &r, theme.text.body, ink, theme);
    }
}

pub(super) fn tree_nodes(b: &FileBrowser, key: &str, parent: Option<&str>, clip: Rect) -> Vec<Node> {
    use crate::widget::{flag, name, node};
    let mut out = Vec::new();
    let mut root = node(key, parent, Role::Canvas, "Files", b.rect, clip);
    root.value = name(&b.root).into();
    out.push(root);
    let clip = b.rect.intersection(clip);
    let places = format!("{key}/places");
    out.push(node(&places, Some(key), Role::List, "Places", b.layout.sidebar, clip));
    for (i, (r, p)) in b.place_rects().into_iter().zip(&b.places).enumerate() {
        let mut n = node(&format!("{places}/{i}"), Some(&places), Role::Listitem, &name(&p.name), r, clip);
        n.value = name(&p.path).into();
        flag(&mut n, Flag::Hovered, b.hover == Hover::Place(i));
        out.push(n);
    }
    let parts = path::parts(&b.root);
    for (r, i) in b.part_rects() {
        let label = if i == 0 { String::from("Computer") } else { name(parts[i].0) };
        let mut n = node(&format!("{key}/path/{i}"), Some(key), Role::Button, &label, r, clip);
        n.value = name(parts[i].1).into();
        out.push(n);
    }
    let (n_col, s_col, d_col) = b.columns();
    for (col, r, label) in [(Column::Name, n_col, "Name"), (Column::Size, s_col, "Size"), (Column::Modified, d_col, "Modified")] {
        if r.w <= 0 {
            continue;
        }
        let cell = Rect::new(r.x, b.layout.header.y, r.w, b.layout.header.h);
        let mut n = node(&format!("{key}/column/{label}"), Some(key), Role::Button, label, cell, clip);
        let sorted = b.model.sort.column == col;
        flag(&mut n, Flag::Selected, sorted);
        if sorted {
            n.value = if b.model.sort.ascending { "ascending" } else { "descending" }.into();
        }
        out.push(n);
    }
    let rows = format!("{key}/rows");
    let mut list = node(&rows, Some(key), Role::List, "Files", b.layout.list, clip);
    list.value = serde_json::json!({ "rows": b.model.rows.len(), "scroll": b.scroll, "hidden": b.model.show_hidden });
    out.push(list);
    let view = b.layout.list.intersection(clip);
    let first = (b.scroll / b.layout.row_h.max(1)) as usize;
    let shown = (b.layout.list.h / b.layout.row_h.max(1)) as usize + 2;
    for row in first..(first + shown).min(b.model.rows.len()) {
        let info = b.model.rows[row];
        let r = b.row_rect(row);
        let k = format!("{rows}/{row}");
        let n = match info.kind {
            RowKind::Entry(_) => {
                let Some(e) = b.model.entry(&info) else { continue };
                let full = path::join(b.model.folder_path(info.folder), &e.name);
                let mut n = node(&k, Some(&rows), Role::Listitem, &name(&e.name), r, view);
                n.value = serde_json::json!({ "path": name(&full), "depth": info.depth, "folder": e.is_dir });
                flag(&mut n, Flag::Selected, b.selection.contains(&full));
                flag(&mut n, Flag::Expanded, e.is_dir && b.model.is_expanded(&full));
                flag(&mut n, Flag::Enabled, b.allowed(e));
                flag(&mut n, Flag::Hovered, b.hover == Hover::Row(row));
                n
            }
            RowKind::Loading => node(&k, Some(&rows), Role::Status, "Loading", r, view),
            RowKind::Empty => node(&k, Some(&rows), Role::Status, "Empty", r, view),
            RowKind::Failed => {
                let m = match b.model.folder_listing(info.folder) {
                    Listing::Failed(m) => name(m),
                    _ => String::new(),
                };
                node(&k, Some(&rows), Role::Status, &m, r, view)
            }
        };
        out.push(n);
    }
    if b.content_h() > b.layout.list.h {
        let mut n = node(&format!("{key}/scroll"), Some(key), Role::ScrollThumb, "", b.thumb(), clip);
        flag(&mut n, Flag::Pressed, b.thumb_drag.is_some());
        out.push(n);
    }
    if let Some(rn) = &b.rename {
        use crate::widget::Widget;
        out.push(rn.field.tree_node(&format!("{key}/rename"), Some(key), clip));
    }
    if let Some(g) = &b.goto {
        use crate::widget::Widget;
        let panel = b.goto_panel();
        let dk = format!("{key}/goto");
        out.push(node(&dk, Some(key), Role::Dialog, "Go to folder", panel, clip));
        out.push(g.field.tree_node(&format!("{dk}/field"), Some(&dk), clip));
        if let Some(e) = &g.error {
            out.push(node(&format!("{dk}/error"), Some(&dk), Role::Status, &name(e), panel, clip));
        }
        for (i, c) in g.choices.iter().take(8).enumerate() {
            let mut n = node(&format!("{dk}/choice/{i}"), Some(&dk), Role::Listitem, &name(c), b.choice_rect(&panel, i), clip);
            flag(&mut n, Flag::Selected, g.picked == Some(i));
            out.push(n);
        }
    }
    out
}
