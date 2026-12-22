//! Where Preferences puts things, in logical units, from the look's sizes alone (ruling
//! DEV-628): the sidebar, a pane's header, and the cards each pane stacks under it. The
//! drawing in bprefs.rs scales these to the window; the model test checks that the cards fit
//! the window under the three looks.

use libbui::Theme;

/// A rectangle: x, y, width, height.
pub type Area = [i32; 4];

/// The window's logical size.
pub const WINDOW: [i32; 2] = [760, 520];

pub fn bottom(r: Area) -> i32 {
    r[1] + r[3]
}

/// The pane list down the window's left side.
pub fn sidebar(t: &Theme) -> Area {
    [0, 0, t.sidebar.width, WINDOW[1]]
}

/// Row `i` of the pane list.
pub fn pane_row(t: &Theme, i: usize) -> Area {
    let s = t.space;
    [s.m, s.l + i as i32 * t.sidebar.row_height, t.sidebar.width - 2 * s.m, t.sidebar.row_height]
}

/// The pane's content column: past the sidebar, inset by the spacing scale on both sides.
pub fn column(t: &Theme) -> (i32, i32) {
    let left = t.sidebar.width + t.space.xxl;
    (left, WINDOW[0] - t.space.xxl - left)
}

/// The header's tile; the title and description sit to its right.
pub fn header_tile(t: &Theme) -> Area {
    let (left, _) = column(t);
    [left, t.space.xl, t.tiles.large, t.tiles.large]
}

/// Where the first card starts: under the header by the group gap.
pub fn content_top(t: &Theme) -> i32 {
    bottom(header_tile(t)) + t.space.xl
}

/// The line kept at the window's foot for the status message.
pub fn status_line(t: &Theme) -> Area {
    let (left, width) = column(t);
    [left, WINDOW[1] - t.space.m - t.row_height, width, t.row_height]
}

/// A section's caption line above a card, and the card's top under it.
pub fn caption(t: &Theme, top: i32) -> (Area, i32) {
    let (left, width) = column(t);
    let h = t.row_height - t.space.s;
    ([left, top, width, h], top + h + t.space.xs)
}

/// A card of `rows` rows each `row_h` tall at `top`.
pub fn card(t: &Theme, top: i32, rows: usize, row_h: i32) -> Area {
    let (left, width) = column(t);
    [left, top, width, rows as i32 * row_h]
}

/// The lowest a card may reach: above the status line by the spacing scale.
pub fn floor(t: &Theme) -> i32 {
    status_line(t)[1] - t.space.s
}

/// The About pane: the hero card, then the captioned hardware card and, below it, the
/// captioned software card. A look whose two cards do not both fit above the status line
/// gets one captioned card holding the hardware rows and then the software rows.
pub struct AboutLayout {
    pub hero: Area,
    pub hardware_caption: Area,
    pub hardware: Area,
    /// The software card's caption and card; absent when its rows are in `hardware`.
    pub software: Option<(Area, Area)>,
}

pub fn about(t: &Theme, hardware_rows: usize, software_rows: usize) -> AboutLayout {
    let g = t.group;
    let hero = card(t, content_top(t), 1, t.tiles.hero + 2 * g.pad);
    let (hardware_caption, top) = caption(t, bottom(hero) + g.gap);
    let hardware = card(t, top, hardware_rows, g.row_height);
    let (software_caption, below) = caption(t, bottom(hardware) + g.gap);
    let software = card(t, below, software_rows, g.row_height);
    if bottom(software) <= floor(t) {
        return AboutLayout { hero, hardware_caption, hardware, software: Some((software_caption, software)) };
    }
    let hardware = card(t, top, hardware_rows + software_rows, g.row_height);
    AboutLayout { hero, hardware_caption, hardware, software: None }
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
}

/// The detail card's rows after its head: the password and the account type.
pub const DETAIL_ROWS: usize = 2;

pub fn users(t: &Theme, accounts: usize, me: bool) -> UsersLayout {
    let g = t.group;
    let (left, width) = column(t);
    let detail_head = t.tiles.avatar_large + 2 * t.space.m;
    let detail_h = detail_head + DETAIL_ROWS as i32 * g.row_height;
    let buttons_h = t.control_height + 2 * t.space.s;
    let me_h = if me { g.row_height + g.gap } else { 0 };
    // The list takes what the header, the buttons, the cards, and the status line leave.
    let room = floor(t) - content_top(t) - buttons_h - g.gap - me_h - detail_h;
    let visible = ((room / g.tall_row_height).max(1) as usize).min(accounts.max(1));
    let list = card(t, content_top(t), visible, g.tall_row_height);
    let side = t.control_height;
    let y = bottom(list) + t.space.s;
    let add = [left, y, side, side];
    let remove = [left + side + t.space.xs, y, side, side];
    let reason_x = remove[0] + side + t.space.m;
    let reason = [reason_x, y, left + width - reason_x, side];
    let mut next = y + side + t.space.s + g.gap;
    let me = me.then(|| {
        let card = [left, next, width, g.row_height];
        next += g.row_height + g.gap;
        card
    });
    let detail = [left, next, width, detail_h];
    UsersLayout { visible, list, add, remove, reason, me, detail, detail_head }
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
}

/// The settings card's rows: name servers, host name, gateway, and the DHCP client.
pub const SETTINGS_ROWS: usize = 4;

pub fn network(t: &Theme, interfaces: usize, most: usize) -> NetworkLayout {
    let g = t.group;
    let (left, width) = column(t);
    let (interfaces_caption, top) = caption(t, content_top(t));
    let interfaces = card(t, top, interfaces.clamp(1, most.max(1)), g.row_height);
    let actions = [left, bottom(interfaces) + t.space.s, width, t.control_height];
    let (settings_caption, below) = caption(t, bottom(actions) + g.gap);
    let settings = card(t, below, SETTINGS_ROWS, g.row_height);
    NetworkLayout { interfaces_caption, interfaces, actions, settings_caption, settings }
}
