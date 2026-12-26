//! The others in a session, over the image: where each of them points, with a name beside the
//! pointer, and the stroke each of them is drawing. None of it is part of the drawing.
//!
//! `Cursors` keeps what each one last sent (`libcollab::wire::Presence`). A pointer glides to a new
//! place in the time that the news of it took, fades once it is still or off the image, and goes at
//! once with its person. `step` gives the part of the window that this changed, and nothing while
//! nothing moves.
//!
//! One that is outside the view has an arrow at the view's edge that points to it, with the name, for as long as its person
//! is in the session.
use super::{canvas::{shape::Style, textures::Paint, Canvas, Point}, jiggle::Pull, layout::LINES, libgfx, shapes, stroke::Stroke, union, view::{Look, View}, Clip, Color, Rect, Surface};
use libcollab::wire::{Change, Id, Presence};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// The colors for people: dark enough for a white name.
const COLORS: [[u8; 3]; 8] = [[208, 48, 48], [24, 96, 216], [16, 128, 72], [176, 72, 0], [128, 56, 184], [0, 120, 136], [192, 32, 128], [96, 88, 16]];
/// How long a pointer that stays still shows, and how long it then fades.
const STILL: Duration = Duration::from_secs(3);
const FADE: Duration = Duration::from_millis(320);
/// The steps of a fade: the toolkit draws a translucent fill in as many.
const LEVELS: u32 = 16;
/// The least time between two steps of a glide, and between two messages.
const FRAME: Duration = Duration::from_millis(16);
const SEND: Duration = Duration::from_millis(33);
/// A glide takes as long as the news of it did, within these.
const GLIDE: [Duration; 2] = [SEND, Duration::from_millis(100)];
/// The name label's text size and height, and what it keeps from the pointer, in logical units.
pub const LABEL_SIZE: f32 = 12.0;
const LABEL: i32 = 18;
const LABEL_AT: (i32, i32) = (10, 16);
/// A name in the label has at most so many characters.
const NAME: usize = 24;
/// The pointer's box and outline, in logical units, its tip at the box's corner.
const ARROW: (i32, i32) = (12, 18);
const ARROW_OUTLINE: [[f32; 2]; 7] = [[0.0, 0.0], [0.0, 14.0], [3.2, 11.2], [5.6, 16.6], [8.0, 15.5], [5.7, 10.3], [10.0, 10.0]];

/// The label's room beside its text, and the opacity, of 255, of each of the two fills under it: one
/// alone lets too much of a white drawing through for a white name.
const LABEL_PAD: i32 = 6;
const LABEL_ALPHA: u32 = 192;
/// The first of the names that libgfx keeps these outlines under.
const KEY: u64 = 0x6B17 << 48;

/// How far an arrow at the view's edge keeps from that, and how far it reaches from its middle, in logical units.
pub const INSET: i32 = 16;
const AWAY: i32 = 13;

/// One pointer as the window shows it, in device pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shown {
    tip: (i32, i32),
    /// Its opacity, of `LEVELS`.
    level: u32,
    /// The wide pen it holds, by its radius.
    ring: Option<i32>,
    label: Rect,
    /// Where an arrow at the view's edge points, for one outside the view.
    away: Option<(f32, f32)>,
}
impl Shown {
    fn bounds(&self, s: i32) -> Clip {
        let (x, y) = self.tip;
        if self.away.is_some() { return union(around(self.tip, s), Clip::new(self.label.x, self.label.y, self.label.w, self.label.h)); }
        // The pointer's white edge lies a unit outside it, and the ring's two.
        let parts = [Clip::new(x - s, y - s, (ARROW.0 + 2) * s, (ARROW.1 + 2) * s), Clip::new(self.label.x, self.label.y, self.label.w, self.label.h)];
        let ring = self.ring.map(|r| Clip::new(x - r - 2 * s, y - r - 2 * s, 2 * r + 4 * s, 2 * r + 4 * s));
        parts.into_iter().chain(ring).reduce(union).unwrap_or(parts[0])
    }
}

struct Cursor {
    name: String,
    color: [u8; 3],
    /// The label's text, in device pixels, once it is measured.
    width: Option<i32>,
    presence: Presence,
    /// The glide: from where, to where, since when, and for how long, in image pixels.
    from: (f32, f32),
    to: (f32, f32),
    since: Instant,
    glide: Duration,
    /// When it last moved, or left the image; `None` before it was first there.
    moved: Option<Instant>,
    shown: Option<Shown>,
}
impl Cursor {
    fn new(now: Instant, name: &str, color: [u8; 3]) -> Self {
        let name = name.chars().map(|c| if c.is_control() { '\u{fffd}' } else { c }).take(NAME).collect();
        Self { name, color, width: None, presence: Presence::default(), from: (0.0, 0.0), to: (0.0, 0.0), since: now, glide: GLIDE[0], moved: None, shown: None }
    }
    fn stroke(&self, paper: Paint) -> Stroke<'_> { stroke(&self.presence, paper) }
    fn at(&self, now: Instant) -> (f32, f32) {
        let part = (now.duration_since(self.since).as_secs_f32() / self.glide.as_secs_f32()).min(1.0);
        (self.from.0 + (self.to.0 - self.from.0) * part, self.from.1 + (self.to.1 - self.from.1) * part)
    }
    /// Its opacity now, of `LEVELS`.
    fn level(&self, now: Instant) -> u32 {
        let Some(moved) = self.moved else { return 0 };
        let still = if self.presence.at.is_some() { STILL } else { Duration::ZERO };
        let faded = now.duration_since(moved).saturating_sub(still).min(FADE);
        LEVELS - LEVELS * faded.as_millis() as u32 / FADE.as_millis() as u32
    }
    /// Take the newest of what its person sent.
    fn take(&mut self, now: Instant, presence: &Presence) {
        let seen = self.level(now) > 0;
        if let Some((x, y)) = presence.at {
            let to = (x as f32, y as f32);
            // One that was not to be seen comes up where it is.
            self.from = if seen { self.at(now) } else { to };
            self.glide = now.duration_since(self.since).clamp(GLIDE[0], GLIDE[1]);
            (self.to, self.since, self.moved) = (to, now, Some(now));
        } else if seen && self.presence.at.is_some() {
            self.moved = Some(now);
        }
        self.presence = presence.clone();
    }
    /// How the window shows it now.
    fn show(&self, now: Instant, place: &View) -> Option<Shown> {
        self.moved?;
        let (s, view, (x, y)) = (place.scale, place.window, self.at(now));
        let spot = place.exact_spot((x + 0.5, y + 0.5));
        let (w, h) = (self.width.unwrap_or(0) + 2 * LABEL_PAD * s, LABEL * s);
        if let Some((tip, (dx, dy))) = place.beside(spot, INSET * s) {
            // The name lies on the arrow's inner side.
            let far = (dx.abs() * w as f32 + dy.abs() * h as f32) / 2.0 + (AWAY * s) as f32;
            let inside = |at: i32, by: f32, size: i32, from: i32, room: i32| ((at as f32 - by * far) as i32 - size / 2).clamp(from + s, (from + room - size - s).max(from + s));
            let label = Rect::new(inside(tip.0, dx, w, view.x, view.w), inside(tip.1, dy, h, view.y, view.h), w, h);
            return Some(Shown { tip, level: LEVELS, ring: None, label, away: Some((dx, dy)) });
        }
        let level = self.level(now);
        if level == 0 { return None; }
        let tip = (spot.0.floor() as i32, spot.1.floor() as i32);
        let width = i32::from(self.presence.width);
        // The tools that draw no line send the thinnest.
        let ring = (width >= LINES[0]).then_some(place.long(width) / 2);
        // The label keeps inside the view, on the pointer's other side at its right and its foot.
        let beside = |tip: i32, by: i32, size: i32, end: i32| if tip + by * s + size > end { tip - 4 * s - size } else { tip + by * s };
        let label = Rect::new(beside(tip.0, LABEL_AT.0, w, view.x + view.w).max(view.x), beside(tip.1, LABEL_AT.1, h, view.y + view.h), w, h);
        Some(Shown { tip, level, ring, label, away: None })
    }
}

#[derive(Default)]
pub struct Cursors {
    others: BTreeMap<u8, Cursor>,
    /// The names that have a color of their own; the rest goes by the number in the session.
    named: Vec<(String, [u8; 3])>,
    place: Option<Look>,
    scale: i32,
    stepped: Option<Instant>,
    /// What the others were last told of this user, and when.
    mine: Presence,
    sent: Option<Instant>,
    /// Whether a change of `mine` came too soon after the last message.
    waiting: bool,
}
impl Cursors {
    pub fn of(named: Vec<(String, [u8; 3])>) -> Self { Self { named, ..Self::default() } }
    /// Somebody's color.
    pub fn color(&self, peer: u8) -> [u8; 3] { self.others.get(&peer).map_or(color_at(peer.into()), |cursor| cursor.color) }
    /// What to tell the others now that this user's presence is `mine`: nothing while it is as it
    /// was, or so soon after the last message. The end of a stroke does not wait, so that the
    /// stroke itself takes its place without a gap.
    pub fn news(&mut self, now: Instant, mine: Presence, others: bool) -> Option<Presence> {
        self.waiting = false;
        if mine == self.mine { return None; }
        let released = mine.points.is_empty() && !self.mine.points.is_empty() || mine.held.is_none() && self.mine.held.is_some();
        let soon = self.sent.is_some_and(|sent| now.duration_since(sent) < SEND);
        if others && soon && !released { self.waiting = true; return None; }
        self.mine = mine;
        if !others { return None; }
        self.sent = Some(now);
        Some(self.mine.clone())
    }

    /// How long until `news` or `step` has something to do with nothing new from anybody: a message
    /// that came too soon after the last, a glide or a fade under way, or a pointer at rest that
    /// will fade. `None` while nothing moves.
    pub fn wake(&self, now: Instant) -> Option<Duration> {
        let news = self.sent.filter(|_| self.waiting).map(|sent| sent + SEND);
        let frame = self.stepped.map_or(now, |last| last + FRAME);
        let moving = self.others.values().filter_map(|cursor| {
            let (moved, shown) = (cursor.moved?, cursor.shown?);
            let fades = if cursor.presence.at.is_some() { moved + STILL } else { moved };
            let arrived = self.stepped.is_some_and(|last| last >= cursor.since + cursor.glide);
            if arrived && shown.away.is_some() { return None; }
            Some(if arrived && now < fades { fades } else { frame })
        });
        news.into_iter().chain(moving).min().map(|due| due.saturating_duration_since(now))
    }

    /// Measure the names again, in what may be a new font.
    pub fn measure_again(&mut self) { for cursor in self.others.values_mut() { cursor.width = None; } }

    /// Take in what came from the others, and move their pointers on; returns the part of the
    /// window that changed. `measure` gives a name's width.
    pub fn step(&mut self, now: Instant, model: &mut super::collab::Model, view: &View, mut measure: impl FnMut(&str) -> i32) -> Option<Clip> {
        let news = std::mem::take(&mut model.moved);
        if self.others.is_empty() && news.is_empty() { return None; }
        let (paper, scale) = (model.canvas.base(), view.scale);
        self.scale = scale;
        let mut damage: Option<Clip> = None;
        let mut add = |clip: Option<Clip>| if let Some(clip) = clip { damage = Some(damage.map_or(clip, |d| union(d, clip))); };
        let gone: Vec<u8> = self.others.keys().copied().filter(|peer| !model.pointers.contains_key(peer)).collect();
        for cursor in gone.into_iter().filter_map(|peer| self.others.remove(&peer)) {
            add(cursor.shown.map(|shown| shown.bounds(scale)));
            add(cursor.stroke(paper).bounds().map(|part| view.damage(part)));
        }
        for peer in &news {
            let Some(presence) = model.pointers.get(peer) else { continue };
            let cursor = self.others.entry(*peer).or_insert_with(|| {
                let name = model.peers.get(peer).map_or("", |name| name);
                Cursor::new(now, name, self.named.iter().find(|(known, _)| known == name).map_or(color_at((*peer).into()), |(_, color)| *color))
            });
            let was = cursor.presence.clone();
            cursor.take(now, presence);
            add(stroke(&was, paper).change(&cursor.stroke(paper)).map(|part| view.damage(part)));
        }
        let due = self.stepped.is_none_or(|last| now.duration_since(last) >= FRAME);
        if due || !news.is_empty() || self.place != Some(view.look()) {
            (self.stepped, self.place) = (Some(now), Some(view.look()));
            for cursor in self.others.values_mut() {
                if cursor.width.is_none() { cursor.width = Some(measure(&cursor.name)); }
                let next = cursor.show(now, view);
                if next == cursor.shown { continue; }
                for shown in [cursor.shown, next].into_iter().flatten() { add(Some(shown.bounds(scale))); }
                cursor.shown = next;
            }
        }
        damage.map(|d| overlap(d, view.window)).filter(|d| !d.is_empty())
    }
    /// The place that an arrow at the edge points to, for a press on that or on its name.
    pub fn pointed(&self, (x, y): (i32, i32)) -> Option<Point> {
        self.others.values().find(|cursor| cursor.shown.is_some_and(|shown| shown.away.is_some() && !overlap(shown.bounds(self.scale), Clip::new(x, y, 1, 1)).is_empty()))
            .map(|cursor| (cursor.to.0 as i32, cursor.to.1 as i32))
    }
    /// Those arrows: whose each is, and where it lies in the window.
    pub fn arrows(&self) -> impl Iterator<Item = (&str, Clip)> { self.others.values().filter_map(|cursor| cursor.shown.filter(|shown| shown.away.is_some()).map(|shown| (&cursor.name[..], shown.bounds(self.scale)))) }

    /// Where the others hold the Pull tool down.
    pub fn pulls(&self) -> impl Iterator<Item = Pull> + '_ {
        self.others.iter().filter(|(_, cursor)| usize::from(cursor.presence.tool) == super::PULL)
            .filter_map(|(&owner, cursor)| Some(Pull { owner, press: *cursor.presence.points.first()?, at: *cursor.presence.points.last()? }))
    }
    /// What each of the others does, and the points of it.
    pub fn hands(&self) -> impl Iterator<Item = (u8, &Presence, &[Point])> { self.others.iter().map(|(&owner, cursor)| (owner, &cursor.presence, &cursor.presence.points[..])) }
    /// The things of the drawing that the others have in hand, each as it is there.
    pub fn held(&self) -> impl Iterator<Item = &(Id, Change)> { self.others.values().filter_map(|cursor| cursor.presence.held.as_ref()) }
    /// The strokes that the others are drawing.
    pub fn strokes(&self, paper: Paint) -> impl Iterator<Item = Stroke<'_>> { self.others.values().map(move |cursor| cursor.stroke(paper)) }

    /// Draw the pointers over the drawing, and with `text` each name. `image` gives the pixels of the drawing right of a
    /// place and below it.
    pub fn draw(&self, fb: &mut Surface, image: impl Fn(Point) -> Canvas, mut text: impl FnMut(&mut Surface, &str, i32, Clip, Color)) {
        if self.place.is_none() { return; }
        let s = self.scale;
        for cursor in self.others.values() {
            let Some(Shown { tip: (x, y), level, ring, label, away }) = cursor.shown else { continue };
            let color = cursor.color;
            if let Some(way) = away {
                draw_arrow(fb, (x, y), way, s, rgb(color));
                libgfx::smooth::rounded_rect(fb, label.x, label.y, label.w, label.h, label.h / 4, rgb(color));
                text(fb, &cursor.name, label.x + LABEL_PAD * s, Clip::new(label.x, label.y, label.w, label.h), rgb([255; 3]));
                continue;
            }
            // Only a plain fill can be translucent, so the rest fades into the drawing's own color there.
            let under = average(&image((cursor.to.0 as i32, cursor.to.1 as i32)));
            let faded = |c: [u8; 3]| rgb(mix(c, under, level, LEVELS));
            if let Some(r) = ring {
                let d = 2 * (r + 2 * s);
                for (at, c) in [(1, [255; 3]), (0, color)] {
                    let key = KEY | 1 << 40 | (at as u64) << 32 | (r as u64) << 8 | s as u64;
                    let circles = || vec![circle(d, r + (at + 1) * s, false), circle(d, r + at * s, true)];
                    libgfx::smooth::outline(fb, key, x - d / 2, y - d / 2, d, d, circles, faded(c));
                }
            }
            for (dx, dy, c) in [(-s, 0, [255; 3]), (s, 0, [255; 3]), (0, -s, [255; 3]), (0, s, [255; 3]), (0, 0, color)] {
                let arrow = || vec![ARROW_OUTLINE.iter().map(|p| p.map(|v| v * s as f32)).collect()];
                libgfx::smooth::outline(fb, KEY | s as u64, x + dx, y + dy, ARROW.0 * s, ARROW.1 * s, arrow, faded(c));
            }
            // The label lets the drawing under it show through a little.
            let mut behind = under;
            for _ in 0..2 {
                shapes::shade_rounded(fb, label.x, label.y, label.w, label.h, label.h / 4, [0; 4], rgb(color), (LABEL_ALPHA * level / LEVELS) as u8);
                behind = mix(color, behind, LABEL_ALPHA * level, 255 * LEVELS);
            }
            text(fb, &cursor.name, label.x + LABEL_PAD * s, Clip::new(label.x, label.y, label.w, label.h), rgb(mix([255; 3], behind, level, LEVELS)));
        }
    }
}

/// One of the colors for people, by a number.
pub fn color_at(i: usize) -> [u8; 3] { COLORS[i % COLORS.len()] }
/// The points of a stroke that is drawn as it grows: what a fill will reach shows once it is done, and
/// a text comes whole. A hand that pulls draws nothing.
fn drawn(tool: u8, points: &[Point]) -> &[Point] { if matches!(tool, 5 | 7 | 8 | 10) { &[] } else { points } }
/// What it draws, on paper with that paint.
fn stroke(presence: &Presence, paper: Paint) -> Stroke<'_> {
    let paint = if presence.tool == 6 { paper } else { presence.paint.into() };
    Stroke { tool: presence.tool.into(), width: presence.width.into(), style: Style::of(presence.style), paint, points: drawn(presence.tool, &presence.points) }
}
/// The part of the window that an arrow at the view's edge takes with its middle at a place.
pub fn around((x, y): (i32, i32), s: i32) -> Clip { let r = (AWAY + 2) * s; Clip::new(x - r, y - r, 2 * r + 1, 2 * r + 1) }
/// Draw an arrow at the view's edge that points along `way`, with a white edge to show on any color.
pub fn draw_arrow(fb: &mut Surface, (x, y): (i32, i32), way: (f32, f32), s: i32, color: Color) {
    const TURNS: f32 = 64.0;
    let turn = (way.1.atan2(way.0) / std::f32::consts::TAU * TURNS).round().rem_euclid(TURNS);
    let (sin, cos) = (turn / TURNS * std::f32::consts::TAU).sin_cos();
    let r = AWAY + 2;
    for (i, (reach, color)) in [(13.0, Color::rgb(255, 255, 255)), (10.0, color)].into_iter().enumerate() {
        let form = || vec![[(1.0, 0.0), (-0.75, -0.8), (-0.35, 0.0), (-0.75, 0.8)].map(|(along, side): (f32, f32)| {
            [(r as f32 + reach * (along * cos - side * sin)) * s as f32, (r as f32 + reach * (along * sin + side * cos)) * s as f32]
        }).to_vec()];
        libgfx::smooth::outline(fb, KEY | 2 << 40 | (i as u64) << 32 | (turn as u64) << 8 | s as u64, x - r * s, y - r * s, 2 * r * s, 2 * r * s, form, color);
    }
}
fn rgb(c: [u8; 3]) -> Color { Color::rgb(c[0], c[1], c[2]) }
/// `part` of `whole` parts of `a`, and `b` for the rest.
fn mix(a: [u8; 3], b: [u8; 3], part: u32, whole: u32) -> [u8; 3] {
    std::array::from_fn(|i| ((u32::from(a[i]) * part + u32::from(b[i]) * (whole - part)) / whole) as u8)
}
/// The color of some pixels taken together.
fn average(image: &Canvas) -> [u8; 3] {
    let mut sum = [0u32; 3];
    for pixel in image.pixels().chunks_exact(3) { for (sum, v) in sum.iter_mut().zip(pixel) { *sum += u32::from(*v); } }
    sum.map(|v| v.checked_div(image.pixels().len() as u32 / 3).unwrap_or(255) as u8)
}
/// A circle in the middle of a square with side `d`, wound one way or the other.
fn circle(d: i32, radius: i32, back: bool) -> Vec<[f32; 2]> {
    let mut points: Vec<[f32; 2]> = (0..64).map(|i| {
        let (sin, cos) = (i as f32 * std::f32::consts::TAU / 64.0).sin_cos();
        [d as f32 / 2.0 + radius as f32 * cos, d as f32 / 2.0 + radius as f32 * sin]
    }).collect();
    if back { points.reverse(); }
    points
}
pub fn overlap(a: Clip, b: Clip) -> Clip {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    Clip::new(x, y, ((a.x + a.w).min(b.x + b.w) - x).max(0), ((a.y + a.h).min(b.y + b.h) - y).max(0))
}
