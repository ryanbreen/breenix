//! Form, with its stepper and its choice: libbui::widget::form.
use libbui::tree::Node;
use libbui::widget::form::{Form, FormEvent, Row, Section};
use libbui::widget::list::ListItem;
use libbui::{drawing, InputState, Key, KeyInput, Rect, Theme};
use libgfx::surface::Surface;

use crate::page::{self, hover_at, Layout, Reply};

const NOWHERE: Rect = Rect { x: 0, y: 0, w: 0, h: 0 };
const WALLPAPERS: [&str; 4] = ["Dusk", "Dawn", "Mountains at first light", "Plain"];

/// The caption of the form shown as a dialog has it.
const DIALOG: &str = "In a dialog";

/// What the live form sets.
struct Settings {
    name: usize,
    wallpaper: usize,
    login: bool,
    minutes: i32,
}

/// A form of each kind of row, showing `s`.
fn sections(s: &Settings) -> Vec<Section> {
    let names = ["Office", "Travel", "Presentation"];
    vec![
        Section::new("Profile")
            .list("profile", "Profiles", names.iter().map(|n| ListItem::new(n, n)).collect(), Some(s.name))
            .button("add", "Add Profile\u{2026}", true)
            .button("remove", "Remove", s.name != 0)
            .note("The first profile stays."),
        Section::new("Desktop")
            .row(Row::field("title", "Name", 40).filled("Reading room"))
            .row(Row::choice("wallpaper", "Wallpaper", WALLPAPERS, s.wallpaper))
            .row(Row::stepper("minutes", "Minutes until the screen locks", s.minutes, 1..=60))
            .row(Row::switch("login", "Open at login", s.login)),
        Section::new("About")
            .row(Row::value("version", "Version", "1.4"))
            .row(Row::button("update", "Updates", "Check Now").showing("Checked today")),
    ]
}

pub struct Page {
    states: Vec<(&'static str, Form)>,
    live: Form,
    set: Settings,
    report: String,
}

impl Page {
    pub fn new() -> Self {
        let set = Settings { name: 0, wallpaper: 1, login: true, minutes: 10 };
        let mut live = Form::new(NOWHERE);
        live.set_sections(sections(&set));
        Self { states: Vec::new(), live, set, report: String::new() }
    }

    fn said(&mut self, event: FormEvent) -> bool {
        self.report = match event {
            FormEvent::None => return self.live.last_update_redraw(),
            FormEvent::Pressed(key) => format!("Pressed {key}"),
            FormEvent::Toggled(key, on) => {
                self.set.login = on;
                format!("{key} is {}", if on { "on" } else { "off" })
            }
            FormEvent::Changed(key) | FormEvent::Submitted(key) => format!("{key} is \u{201c}{}\u{201d}", self.live.text(&key)),
            FormEvent::Stepped(key, value) => {
                self.set.minutes = value;
                format!("{key} is {value}")
            }
            FormEvent::Chose(key, i) => {
                self.set.wallpaper = i;
                format!("{key} is {}", WALLPAPERS[i])
            }
            FormEvent::Selected(key, i) => {
                self.set.name = i;
                format!("{key} is row {}", i + 1)
            }
        };
        self.live.set_sections(sections(&self.set));
        true
    }
}

/// `form` in a cell of the states' card, as high as its rows or as `h`.
fn sample(l: &mut Layout, caption: &str, h: Option<i32>, mut form: Form, sections: Vec<Section>) -> Form {
    let w = 420.min(l.inner_width());
    form.set_rect(Rect::new(0, 0, w, 0));
    form.set_sections(sections);
    form.set_rect(l.cell(caption, w, h.unwrap_or(form.content_height())));
    form
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Forms"
    }
    fn about(&self) -> &'static str {
        "Sections of labelled settings. The form lays them out, scrolls, and moves the keyboard."
    }
    fn lay(&mut self, l: &mut Layout) {
        l.states();
        let mut focused = sample(l, "Keyboard focus", None, Form::new(NOWHERE), vec![Section::new("Clock")
            .row(Row::value("date", "Date and time", "2026-12-23 09:41:07"))
            .row(Row::button("zone", "Time zone", "Time Zone\u{2026}").showing("Europe/Paris"))
            .row(Row::switch("network", "Network time", true))
            .row(Row::value("servers", "Time servers", "time.example, clock.example, noon.example, dusk.example"))
            .note("A time set here lasts until the next boot.")]);
        focused.step(true);
        l.new_row();
        let disabled = sample(l, "Disabled rows", None, Form::new(NOWHERE), vec![Section::new("Lock")
            .row(Row::button("password", "Password", "Change Password\u{2026}").enabled(false))
            .row(Row::choice("after", "Lock the screen", ["After 5 minutes"], 0).enabled(false))
            .row(Row::stepper("tries", "Tries", 3, 1..=5).enabled(false))
            .row(Row::field("hint", "Hint", 40).placeholder("No hint").enabled(false))]);
        l.new_row();
        let mut open = sample(l, "Open choice", Some(236), Form::new(NOWHERE), vec![Section::new("Desktop")
            .row(Row::choice("wallpaper", "Wallpaper", WALLPAPERS, 1))
            .row(Row::value("size", "Size", "1280 by 800"))]);
        open.step(true);
        open.key(&KeyInput::new(Key::Space));
        l.new_row();
        let mut plain = sample(l, DIALOG, None, Form::new(NOWHERE).plain(), vec![Section::new("")
            .row(Row::field("name", "Full name", 40).filled("Sam Quill"))
            .row(Row::field("login", "Account name", 32).placeholder("sam"))
            .row(Row::secret("password", "Password"))
            .row(Row::check("admin", "Administrator", true))]);
        plain.focus(Some("login"));
        l.new_row();
        let mut scrolled = sample(l, "Taller than its place", Some(200), Form::new(NOWHERE), sections(&self.set));
        scrolled.focus(Some("minutes"));
        let v = scrolled.rect();
        scrolled.update(&hover_at(v.right() - 6, v.y + 90));
        self.states = vec![
            ("Keyboard focus", focused), ("Disabled rows", disabled), ("Open choice", open), (DIALOG, plain),
            ("Taller than its place", scrolled),
        ];
        let area = l.try_it(340);
        self.live.set_window(l.view());
        self.live.set_rect(area);
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        // Cards stand on a window's background, and a dialog's rows on its panel.
        for form in self.states.iter().filter(|(caption, _)| *caption != DIALOG).map(|(_, form)| form).chain([&self.live]) {
            let r = form.rect();
            drawing::rounded_rect(fb, r.x, r.y, r.w, r.h, theme.group.radius, theme.panel_bg);
        }
        for form in self.states.iter().map(|(_, form)| form).chain([&self.live]) {
            form.draw(fb, theme);
        }
    }
    fn stops(&self) -> usize {
        1
    }
    fn focus(&mut self, stop: Option<usize>) -> Option<Rect> {
        let kept = self.live.focused().map(String::from);
        match (stop, kept) {
            (Some(_), None) => {
                self.live.step(true);
            }
            (None, Some(_)) => self.live.focus(None),
            _ => {}
        }
        stop.map(|_| self.live.rect())
    }
    /// The form moves the keyboard along its own rows, and gives Tab back at either end.
    fn takes_tab(&self) -> bool {
        let stops = self.live.stops();
        self.live.focused().is_some_and(|key| stops.last() != Some(&key))
    }
    fn holds_pointer(&self) -> bool {
        self.live.holds_pointer()
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        let pressed = (input.mouse_pressed && self.live.rect().contains(input.mouse_x, input.mouse_y)).then_some(0);
        let event = self.live.update(input);
        Reply { redraw: self.said(event), pressed }
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        let event = self.live.key(key);
        self.said(event)
    }
    fn wheel(&mut self, x: i32, y: i32, steps: i32) -> bool {
        (self.live.holds_pointer() || self.live.rect().contains(x, y)) && self.live.wheel(0, steps)
    }
    fn wake(&mut self) -> Option<u64> {
        self.live.wake()
    }
    fn tick(&mut self, now_ms: u64) -> bool {
        self.live.tick(now_ms)
    }
    fn report(&self) -> &str {
        &self.report
    }
    fn nodes(&self, parent: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut out = Vec::new();
        for (caption, form) in self.states.iter().map(|(c, f)| (*c, f)).chain([("Try it", &self.live)]) {
            out.extend(form.tree_nodes(&page::key(parent, caption), Some(parent), clip, theme));
        }
        out
    }
}
