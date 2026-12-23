//! Where Preferences puts things, in logical units, from the look's sizes and the window's
//! client size (rulings DEV-628 and DEV-635(2)(c)): the sidebar, a pane's header, the cards
//! each pane stacks under it, and a sheet. The pane's column, header included, scrolls when
//! its cards are taller than the window, and so does a sheet taller than the window;
//! `settle_scroll` keeps the focused control in sight. The drawing in bprefs.rs scales these
//! to the window.

use crate::about;
use crate::app::{App, Button, Focus, Loaded, Pane, Sheet};
use libbui::Theme;

/// A rectangle: x, y, width, height.
pub type Area = [i32; 4];

/// The window's logical size when it opens; after that the layout follows the client size.
pub const WINDOW: [i32; 2] = [760, 520];

/// Interfaces the network pane's list shows at once.
pub const VISIBLE_IFACES: usize = 3;

/// The window's client size in logical units, and how far the pane's column is scrolled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    pub w: i32,
    pub h: i32,
    pub scroll: i32,
}

impl Frame {
    pub fn new(size: [i32; 2], scroll: i32) -> Self {
        Frame { w: size[0], h: size[1], scroll }
    }
}

pub fn bottom(r: Area) -> i32 {
    r[1] + r[3]
}

/// The pane list down the window's left side.
pub fn sidebar(t: &Theme, f: Frame) -> Area {
    [0, 0, t.sidebar.width, f.h]
}

/// Row `i` of the pane list.
pub fn pane_row(t: &Theme, i: usize) -> Area {
    let s = t.space;
    [s.m, s.l + i as i32 * t.sidebar.row_height, t.sidebar.width - 2 * s.m, t.sidebar.row_height]
}

/// The pane's content column: past the sidebar, inset by the spacing scale on both sides.
pub fn column(t: &Theme, f: Frame) -> (i32, i32) {
    let left = t.sidebar.width + t.space.xxl;
    (left, (f.w - t.space.xxl - left).max(0))
}

/// The header's tile; the title and description sit to its right. It scrolls with the column.
pub fn header_tile(t: &Theme, f: Frame) -> Area {
    let (left, _) = column(t, f);
    [left, t.space.xl - f.scroll, t.tiles.large, t.tiles.large]
}

/// Where the first card starts: under the header by the group gap.
pub fn content_top(t: &Theme, f: Frame) -> i32 {
    bottom(header_tile(t, f)) + t.space.xl
}

/// The line kept at the window's foot for the status message.
pub fn status_line(t: &Theme, f: Frame) -> Area {
    let (left, width) = column(t, f);
    [left, f.h - t.space.m - t.row_height, width, t.row_height]
}

/// The lowest the column shows: above the status line by the spacing scale.
pub fn floor(t: &Theme, f: Frame) -> i32 {
    status_line(t, f)[1] - t.space.s
}

/// The part of the window the column is drawn in: right of the sidebar, above the floor.
pub fn viewport(t: &Theme, f: Frame) -> Area {
    let x = t.sidebar.width;
    [x, 0, (f.w - x).max(0), floor(t, f).max(0)]
}

/// A section's caption line above a card, and the card's top under it.
pub fn caption(t: &Theme, f: Frame, top: i32) -> (Area, i32) {
    let (left, width) = column(t, f);
    let h = t.row_height - t.space.s;
    ([left, top, width, h], top + h + t.space.xs)
}

/// A card of `rows` rows each `row_h` tall at `top`.
pub fn card(t: &Theme, f: Frame, top: i32, rows: usize, row_h: i32) -> Area {
    let (left, width) = column(t, f);
    [left, top, width, rows as i32 * row_h]
}

/// The card that says what failed to load, with Retry.
pub fn failed(t: &Theme, f: Frame) -> Area {
    card(t, f, content_top(t, f), 1, t.group.row_height)
}

/// The About pane: the hero card, then the captioned hardware card and, below it, the
/// captioned software card. A look whose two cards do not both fit above the status line of
/// the window it opens in gets one captioned card holding the hardware rows and then the
/// software rows.
pub struct AboutLayout {
    pub hero: Area,
    pub hardware_caption: Area,
    pub hardware: Area,
    /// The software card's caption and card; absent when its rows are in `hardware`.
    pub software: Option<(Area, Area)>,
    pub bottom: i32,
}

pub fn about(t: &Theme, f: Frame, hardware_rows: usize, software_rows: usize) -> AboutLayout {
    let g = t.group;
    let hero = card(t, f, content_top(t, f), 1, t.tiles.hero + 2 * g.pad);
    let (hardware_caption, top) = caption(t, f, bottom(hero) + g.gap);
    let hardware = card(t, f, top, hardware_rows, g.row_height);
    let (software_caption, below) = caption(t, f, bottom(hardware) + g.gap);
    let software = card(t, f, below, software_rows, g.row_height);
    // The choice is made against the window as it opens, so neither a resize nor the scroll
    // moves rows from one card to the other.
    let opening = Frame::new(WINDOW, 0);
    if bottom(software) + f.scroll <= floor(t, opening) {
        return AboutLayout { hero, hardware_caption, hardware, software: Some((software_caption, software)), bottom: bottom(software) };
    }
    let hardware = card(t, f, top, hardware_rows + software_rows, g.row_height);
    AboutLayout { hero, hardware_caption, hardware, software: None, bottom: bottom(hardware) }
}

/// The Users pane: the account list, its + and − buttons with the reason line beside them,
/// the card for your own password when you are not listed, and the selected account's card.
pub struct UsersLayout {
    /// How many accounts the list shows at once.
    pub visible: usize,
    pub list: Area,
    pub add: Area,
    pub remove: Area,
    pub reason: Area,
    /// Who is signed in, with Change Password, when the list has no row for them.
    pub me: Option<Area>,
    pub detail: Area,
    /// The detail card's first row (the account) and its other rows' height.
    pub detail_head: i32,
    pub bottom: i32,
}

/// The detail card's rows after its head: the password and the account type.
pub const DETAIL_ROWS: usize = 2;

impl UsersLayout {
    /// The heights of the detail card's rows: the account, then the password and account type.
    pub fn detail_rows(&self, t: &Theme) -> [i32; 1 + DETAIL_ROWS] {
        [self.detail_head, t.group.row_height, t.group.row_height]
    }

    /// Row `i` of the detail card.
    pub fn detail_row(&self, t: &Theme, i: usize) -> Area {
        let rows = self.detail_rows(t);
        let top: i32 = rows.iter().take(i).sum();
        [self.detail[0], self.detail[1] + top, self.detail[2], rows[i]]
    }

    /// The list's row for account `index` when `selected` is selected, if it is in view.
    pub fn account_row(&self, t: &Theme, selected: usize, index: usize) -> Option<Area> {
        let first = first_shown(selected, self.visible);
        let h = t.group.tall_row_height;
        (index >= first && index < first + self.visible).then(|| [self.list[0], self.list[1] + (index - first) as i32 * h, self.list[2], h])
    }
}

/// The first account the list shows: enough that the selection is on its last row or above.
pub fn first_shown(selected: usize, visible: usize) -> usize {
    selected.saturating_sub(visible.max(1) - 1)
}

pub fn users(t: &Theme, f: Frame, accounts: usize, me: bool) -> UsersLayout {
    let g = t.group;
    let (left, width) = column(t, f);
    let top = content_top(t, f);
    let detail_head = t.tiles.avatar_large + 2 * t.space.m;
    let detail_h = detail_head + DETAIL_ROWS as i32 * g.row_height;
    let buttons_h = t.control_height + 2 * t.space.s;
    let me_h = if me { g.row_height + g.gap } else { 0 };
    // The list takes what the header, the buttons, the cards, and the status line leave in
    // the window, and shows one account at least; the column scrolls for the rest.
    let room = floor(t, f) - (top + f.scroll) - buttons_h - g.gap - me_h - detail_h;
    let visible = ((room / g.tall_row_height).max(1) as usize).min(accounts.max(1));
    let list = card(t, f, top, visible, g.tall_row_height);
    let side = t.control_height;
    let y = bottom(list) + t.space.s;
    let add = [left, y, side, side];
    let remove = [left + side + t.space.xs, y, side, side];
    let reason_x = remove[0] + side + t.space.m;
    let reason = [reason_x, y, (left + width - reason_x).max(0), side];
    let mut next = y + side + t.space.s + g.gap;
    let me = me.then(|| {
        let card = [left, next, width, g.row_height];
        next += g.row_height + g.gap;
        card
    });
    let detail = [left, next, width, detail_h];
    UsersLayout { visible, list, add, remove, reason, me, detail, detail_head, bottom: bottom(detail) }
}

/// The Network pane: the captioned interface card, the row of the changes that act on the
/// chosen interface, and the captioned settings card.
pub struct NetworkLayout {
    pub interfaces_caption: Area,
    pub interfaces: Area,
    /// The row the interface buttons sit on, left to right, with the reason after them.
    pub actions: Area,
    pub settings_caption: Area,
    pub settings: Area,
    pub bottom: i32,
}

/// The settings card's rows: name servers, host name, gateway, and the DHCP client.
pub const SETTINGS_ROWS: usize = 4;

impl NetworkLayout {
    /// The interface card's row for interface `index` when `selected` is chosen, if in view.
    pub fn interface_row(&self, t: &Theme, selected: usize, index: usize) -> Option<Area> {
        let first = first_shown(selected, VISIBLE_IFACES);
        let h = t.group.row_height;
        (index >= first && index < first + VISIBLE_IFACES).then(|| [self.interfaces[0], self.interfaces[1] + (index - first) as i32 * h, self.interfaces[2], h])
    }

    /// Row `i` of the settings card.
    pub fn settings_row(&self, t: &Theme, i: usize) -> Area {
        let h = t.group.row_height;
        [self.settings[0], self.settings[1] + i as i32 * h, self.settings[2], h]
    }
}

pub fn network(t: &Theme, f: Frame, interfaces: usize) -> NetworkLayout {
    let g = t.group;
    let (left, width) = column(t, f);
    let (interfaces_caption, top) = caption(t, f, content_top(t, f));
    let interfaces = card(t, f, top, interfaces.clamp(1, VISIBLE_IFACES), g.row_height);
    let actions = [left, bottom(interfaces) + t.space.s, width, t.control_height];
    let (settings_caption, below) = caption(t, f, bottom(actions) + g.gap);
    let settings = card(t, f, below, SETTINGS_ROWS, g.row_height);
    NetworkLayout { interfaces_caption, interfaces, actions, settings_caption, settings, bottom: bottom(settings) }
}

/// The Date & Time pane: the captioned clock card, the captioned network time card, and the
/// line under them that says how long a manual time lasts or why a change is unavailable.
pub struct DateTimeLayout {
    pub clock_caption: Area,
    pub clock: Area,
    pub network_caption: Area,
    pub network: Area,
    pub hint: Area,
    pub bottom: i32,
}

/// The clock card's rows: the date and time, and the zone.
pub const CLOCK_ROWS: usize = 2;
/// The network time card's rows: the setting, the servers, the client, and its last synchronization.
pub const NETWORK_TIME_ROWS: usize = 4;

impl DateTimeLayout {
    /// Row `i` of the pane, counting the clock card's rows and then the network time card's.
    pub fn row(&self, t: &Theme, i: usize) -> Area {
        let h = t.group.row_height;
        let (card, i) = if i < CLOCK_ROWS { (self.clock, i) } else { (self.network, i - CLOCK_ROWS) };
        [card[0], card[1] + i as i32 * h, card[2], h]
    }
}

pub fn datetime(t: &Theme, f: Frame) -> DateTimeLayout {
    let g = t.group;
    let (left, width) = column(t, f);
    let (clock_caption, top) = caption(t, f, content_top(t, f));
    let clock = card(t, f, top, CLOCK_ROWS, g.row_height);
    let (network_caption, below) = caption(t, f, bottom(clock) + g.gap);
    let network = card(t, f, below, NETWORK_TIME_ROWS, g.row_height);
    let hint = [left, bottom(network) + t.space.s, width, t.row_height];
    DateTimeLayout { clock_caption, clock, network_caption, network, hint, bottom: bottom(hint) }
}

/// A sheet's lines, top to bottom; the drawing sizes its width to its text. A sheet that fits
/// the window is centred in it; a taller one starts near the top and scrolls by `scroll`.
pub struct SheetLayout {
    pub top: i32,
    pub h: i32,
    pub pad: i32,
    /// The height of the title, message, and note lines.
    pub line: i32,
    pub title: i32,
    /// The message's line, when it is not beside the new password.
    pub message: Option<i32>,
    /// The line for an error or "Working…".
    pub note: i32,
    pub fields: Vec<i32>,
    pub check: Option<i32>,
    pub buttons: i32,
    /// How far the sheet can scroll.
    pub max_scroll: i32,
}

/// The layout of a sheet with `fields` fields, the Administrator box when `check`, and its
/// message beside the new password when `beside`, else on a line of its own.
pub fn sheet(t: &Theme, f: Frame, scroll: i32, fields: usize, check: bool, beside: bool) -> SheetLayout {
    let s = t.space;
    let (pad, line, ch) = (s.xl, t.row_height, t.control_height);
    let pitch = ch + s.m;
    let heads = 2 + i32::from(!beside);
    let rows = fields as i32 + i32::from(check);
    let h = pad + heads * line + s.s + rows * pitch + s.m + ch + pad;
    let max_scroll = (h + 2 * s.m - f.h).max(0);
    let top = if max_scroll == 0 { (f.h - h) / 2 } else { s.m } - scroll.clamp(0, max_scroll);
    let title = top + pad;
    let message = (!beside).then_some(title + line);
    let note = title + line * (heads - 1);
    let first = note + line + s.s;
    let field_tops: Vec<i32> = (0..fields).map(|i| first + i as i32 * pitch).collect();
    let check = check.then_some(first + fields as i32 * pitch);
    SheetLayout { top, h, pad, line, title, message, note, fields: field_tops, check, buttons: top + h - pad - ch, max_scroll }
}

/// The layout of the app's open sheet, scrolled by `scroll`.
pub fn sheet_of(t: &Theme, f: Frame, sheet: &Sheet, scroll: i32) -> SheetLayout {
    let beside = sheet.fields.iter().any(|field| field.key == "new");
    self::sheet(t, f, scroll, sheet.fields.len(), sheet.admin.is_some(), beside)
}

/// The top and bottom of a sheet's control `focus`.
fn sheet_band(t: &Theme, l: &SheetLayout, focus: Focus) -> Option<(i32, i32)> {
    let ch = t.control_height;
    match focus {
        Focus::Field(i) => l.fields.get(i).map(|y| (*y, y + ch)),
        Focus::Check => l.check.map(|y| (y, y + ch)),
        Focus::Ok | Focus::Cancel => Some((l.buttons, l.buttons + ch)),
        _ => None,
    }
}

/// How far down the pane's column reaches, scrolled by `f.scroll`.
pub fn column_bottom(t: &Theme, f: Frame, app: &App) -> i32 {
    let failed_bottom = bottom(failed(t, f));
    match app.pane {
        Pane::About => match &app.about {
            Loaded::Ready(a) => about(t, f, about::hardware_rows(a).len(), about::software_rows(a).len()).bottom,
            Loaded::Failed(_) => failed_bottom,
        },
        Pane::Users => match &app.users {
            Loaded::Ready(u) => users(t, f, u.rows.len(), app.unlisted()).bottom,
            Loaded::Failed(_) => failed_bottom,
        },
        Pane::Network => match &app.network {
            Loaded::Ready(n) => network(t, f, n.interfaces.len()).bottom,
            Loaded::Failed(_) => failed_bottom,
        },
        Pane::DateTime => match &app.datetime {
            Loaded::Ready(_) => datetime(t, f).bottom,
            Loaded::Failed(_) => failed_bottom,
        },
    }
}

/// The top and bottom of the focused control, as drawn at `f.scroll` (or, on a sheet, at the
/// sheet's scroll); absent for the pane list, which does not scroll.
pub fn focus_band(t: &Theme, f: Frame, app: &App) -> Option<(i32, i32)> {
    let band = |a: Area| Some((a[1], bottom(a)));
    if let Some(sheet) = &app.sheet {
        return sheet_band(t, &sheet_of(t, f, sheet, sheet.scroll), app.focus);
    }
    match (app.focus, app.pane) {
        (Focus::Panes, _) => None,
        (Focus::Retry, _) => band(failed(t, f)),
        (focus, Pane::Users) => {
            let Loaded::Ready(u) = &app.users else { return None };
            let l = users(t, f, u.rows.len(), app.unlisted());
            match focus {
                Focus::Users => l.account_row(t, app.selected, app.selected).and_then(band),
                Focus::Button(Button::AddUser) => band(l.add),
                Focus::Button(Button::Remove) => band(l.remove),
                Focus::Button(Button::ChangePassword) if app.unlisted() => l.me.and_then(band),
                Focus::Button(Button::ChangePassword | Button::SetPassword) => band(l.detail_row(t, 1)),
                Focus::Button(Button::Admin) => band(l.detail_row(t, 2)),
                _ => None,
            }
        }
        (focus, Pane::Network) => {
            let Loaded::Ready(n) = &app.network else { return None };
            let l = network(t, f, n.interfaces.len());
            match focus {
                Focus::Interfaces => l.interface_row(t, app.iface_selected, app.iface_selected).and_then(band),
                Focus::Button(Button::UseDhcp | Button::SetStatic) => band(l.actions),
                Focus::Button(Button::SetDns) => band(l.settings_row(t, 0)),
                Focus::Button(Button::SetHostname) => band(l.settings_row(t, 1)),
                _ => None,
            }
        }
        (focus, Pane::DateTime) => {
            let l = datetime(t, f);
            match focus {
                Focus::Button(Button::SetTime) => band(l.row(t, 0)),
                Focus::Button(Button::SetZone) => band(l.row(t, 1)),
                Focus::Button(Button::NetworkTime) => band(l.row(t, CLOCK_ROWS)),
                _ => None,
            }
        }
        (_, Pane::About) => None,
    }
}

/// Where a sheet field's text, `width` wide, starts between `left` and `right`: at `left`, or
/// when it is too wide, far enough before `left` that its end, where typing goes, is in view.
pub fn field_text_x(left: i32, right: i32, width: i32) -> i32 {
    left.min(right - width)
}

/// `scroll` moved as little as keeps `band` (unscrolled) between `lo` and `hi` of the view,
/// within 0 to `max`. A band taller than the view keeps its top in sight.
pub fn reveal(scroll: i32, band: (i32, i32), lo: i32, hi: i32, max: i32) -> i32 {
    let mut scroll = scroll;
    if band.1 - scroll > hi {
        scroll = band.1 - hi;
    }
    if band.0 - scroll < lo {
        scroll = band.0 - lo;
    }
    scroll.clamp(0, max)
}

/// Before a frame in a client `size` logical units: keep the column's scroll, and an open
/// sheet's, within what there is to scroll, and when the focus or the selection has moved
/// since the last frame, scroll as little as brings the focused control into sight. The
/// mouse wheel scrolls freely in between.
pub fn settle_scroll(t: &Theme, size: [i32; 2], app: &mut App) {
    let at_rest = Frame::new(size, 0);
    let moved = app.revealed != Some(app.reveal_key());
    app.revealed = Some(app.reveal_key());
    if let Some(sheet) = &app.sheet {
        let l = sheet_of(t, at_rest, sheet, 0);
        let mut scroll = sheet.scroll.clamp(0, l.max_scroll);
        if moved {
            if let Some(band) = sheet_band(t, &l, app.focus) {
                scroll = reveal(scroll, band, t.space.m, size[1] - t.space.m, l.max_scroll);
            }
        }
        if let Some(sheet) = app.sheet.as_mut() {
            sheet.scroll = scroll;
        }
        return;
    }
    let max = (column_bottom(t, at_rest, app) + t.space.m - floor(t, at_rest)).max(0);
    app.scroll = app.scroll.clamp(0, max);
    if moved {
        if let Some(band) = focus_band(t, at_rest, app) {
            app.scroll = reveal(app.scroll, band, t.space.s, floor(t, at_rest), max);
        }
    }
}

