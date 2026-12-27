//! Exercise the retained painter with CPU surfaces at its GPU boundary.
use libbui::{Rect, Theme};
use ::libgfx::color::Color;
use libgfx::surface::Rect as Clip;
use std::cell::Cell;

#[allow(dead_code)] // The painter uses pixel regions and runs, beside the app's editing API.
#[path = "../../../userspace/programs/src/guskit/canvas.rs"]
mod canvas;
use canvas::{textures::Paint, Canvas, Point};
#[allow(dead_code)] // The app opens, saves, and changes drawings.
#[path = "../../../userspace/programs/src/guskit/scene.rs"]
mod scene;
use scene::{Drawing, Thing};
#[allow(dead_code)] // The app's pointer and keys select and pull.
#[path = "../../../userspace/programs/src/guskit/select.rs"]
mod select;
use libcollab::wire::{Area, Change, DrawOp, Id};

#[allow(dead_code)] // The host exercises scale-one painting, not window creation.
#[path = "../../../userspace/programs/src/guskit/dimensions.rs"]
mod dimensions;
#[allow(dead_code)] // Interaction uses the same layout as painting.
#[path = "../../../userspace/programs/src/guskit/layout.rs"]
mod layout;
#[allow(dead_code)] // Tree publication shares the production integer HSV functions.
#[path = "../../../userspace/programs/src/guskit/node.rs"]
mod node;
use layout::Layout;
#[allow(dead_code)] // Painting reads the palette's state; the toolkit draws its buttons.
#[path = "../../../userspace/programs/src/guskit/panel.rs"]
mod panel;
use panel::{Panel, Well};
#[path = "../../../userspace/programs/src/guskit/stroke.rs"]
mod stroke;
#[allow(dead_code)] // The app's pointer sets the corners.
#[path = "../../../userspace/programs/src/guskit/polygon.rs"]
mod polygon;
#[allow(dead_code)] // A session's messages move the pointers; the app sends them.
#[path = "../../../userspace/programs/src/guskit/collab.rs"]
mod collab;
#[allow(dead_code)] // The app sends its own presence and measures again in a new font.
#[path = "../../../userspace/programs/src/guskit/cursors.rs"]
mod cursors;
#[allow(dead_code)] // The app's loop asks for the time of the next moment.
#[path = "../../../userspace/programs/src/guskit/living.rs"]
mod living;
#[allow(dead_code)] // The app's pointer, keys, and arrows move the view.
#[path = "../../../userspace/programs/src/guskit/view.rs"]
mod view;
#[allow(dead_code)] // The app shows another drawing when its tab comes to the front.
#[path = "../../../userspace/programs/src/guskit/screen.rs"]
mod screen;
#[path = "../../../userspace/programs/src/guskit/progress.rs"]
mod progress;
#[allow(dead_code)] // The app's own damage asks where its stroke lies.
#[path = "../../../userspace/programs/src/guskit/paint.rs"]
mod paint;

thread_local! {
    static PRIMITIVES: Cell<usize> = const { Cell::new(0) };
    static BLITS: Cell<usize> = const { Cell::new(0) };
    static PIXELS: Cell<usize> = const { Cell::new(0) };
}

/// What a transparent pixel holds here, a color that nothing in these tests has.
const CLEAR: Color = Color::rgb(251, 1, 254);
struct Surface {
    width: usize,
    height: usize,
    pixels: Vec<Color>,
    clips: Vec<Clip>,
}

impl Surface {
    fn new(width: usize, height: usize, _: libgfx::surface::Format) -> Result<Self, String> {
        Ok(Self {
            width,
            height,
            pixels: vec![Color::WHITE; width * height],
            clips: Vec::new(),
        })
    }

    fn width(&self) -> usize {
        self.width
    }
    fn height(&self) -> usize {
        self.height
    }
    fn batch<R>(&mut self, draw: impl FnOnce(&mut Self) -> R) -> R {
        draw(self)
    }
    fn wait(&self) -> Result<(), String> {
        Ok(())
    }
    fn error(&self) -> Option<i64> { None }
    fn push_clip(&mut self, clip: Clip) {
        self.clips.push(clip);
    }
    fn pop_clip(&mut self) {
        self.clips.pop().expect("clip stack underflow");
    }

    fn store(&mut self, x: i32, y: i32, color: Color) {
        if x >= 0
            && y >= 0
            && (x as usize) < self.width
            && (y as usize) < self.height
            && self
                .clips
                .iter()
                .all(|r| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h)
        {
            self.pixels[y as usize * self.width + x as usize] = color;
        }
    }

    fn clear(&mut self, color: Color) {
        PRIMITIVES.with(|n| n.set(n.get() + 1));
        if self.clips.is_empty() {
            self.pixels.fill(color);
        } else {
            for y in 0..self.height {
                for x in 0..self.width {
                    self.store(x as i32, y as i32, color);
                }
            }
        }
    }

    fn put_pixel(&mut self, x: usize, y: usize, color: Color) {
        PRIMITIVES.with(|n| n.set(n.get() + 1));
        PIXELS.with(|n| n.set(n.get() + 1));
        self.store(x as i32, y as i32, color);
    }
}

mod libgfx {
    pub use ::libgfx::surface;
    pub mod smooth {
        use crate::{Color, Surface};

        pub fn disc(fb: &mut Surface, x: i32, y: i32, d: i32, color: Color) {
            crate::shapes::fill_rect(fb, x, y, d, d, color);
        }

        pub fn rounded_rect(fb: &mut Surface, x: i32, y: i32, w: i32, h: i32, _: i32, color: Color) {
            crate::shapes::fill_rect(fb, x, y, w, h, color);
        }

        /// The outline's whole box, which is what its pointer may change.
        #[allow(clippy::too_many_arguments)]
        pub fn outline(fb: &mut Surface, _: u64, x: i32, y: i32, w: i32, h: i32, _: impl FnOnce() -> Vec<Vec<[f32; 2]>>, color: Color) {
            crate::shapes::fill_rect(fb, x, y, w, h, color);
        }
    }
    pub mod blit {
        use crate::{Surface, BLITS, PRIMITIVES};

        pub fn blit(dst: &mut Surface, src: &Surface, x: i32, y: i32) {
            PRIMITIVES.with(|n| n.set(n.get() + 1));
            BLITS.with(|n| n.set(n.get() + 1));
            for (i, &color) in src.pixels.iter().enumerate() { dst.store(x + (i % src.width) as i32, y + (i / src.width) as i32, color); }
        }

        /// A larger rectangle repeats pixels, and a smaller one has the mean of those that fall on each of its own.
        pub fn blit_stretched(dst: &mut Surface, src: &Surface, to: crate::Clip, from: crate::Clip) {
            PRIMITIVES.with(|n| n.set(n.get() + 1));
            BLITS.with(|n| n.set(n.get() + 1));
            let bin = |at: i32, to: i32, from: i32| { let first = at * from / to; (first, ((at + 1) * from).div_euclid(to).max(first + 1)) };
            let shown = dst.clips.iter().copied().fold(to, crate::cursors::overlap);
            for y in shown.y..shown.y + shown.h {
                let (top, foot) = bin(y - to.y, to.h, from.h);
                for x in shown.x..shown.x + shown.w {
                    let (left, right) = bin(x - to.x, to.w, from.w);
                    let mut sum = [0u32; 3];
                    // A copy that is as large or larger keeps a hole, and one that is smaller makes it black.
                    let keeps = to.w > from.w || to.h > from.h || (to.w, to.h) == (from.w, from.h);
                    let mut hole = false;
                    for (px, py) in (top..foot).flat_map(|py| (left..right).map(move |px| (px, py))) {
                        let c = src.pixels[(from.y + py) as usize * src.width + (from.x + px) as usize];
                        if c == crate::CLEAR { hole |= keeps; continue; }
                        for (sum, v) in sum.iter_mut().zip([c.r, c.g, c.b]) { *sum += u32::from(v); }
                    }
                    if hole { dst.store(x, y, crate::CLEAR); continue; }
                    let [r, g, b] = sum.map(|v| (v / ((right - left) * (foot - top)) as u32) as u8);
                    dst.store(x, y, crate::Color::rgb(r, g, b));
                }
            }
        }

        pub fn blit_over_parts(dst: &mut Surface, src: &Surface, parts: &[(crate::Clip, (i32, i32))]) {
            PRIMITIVES.with(|n| n.set(n.get() + 1));
            for &(r, (sx, sy)) in parts {
                for (x, y) in (0..r.h).flat_map(|y| (0..r.w).map(move |x| (x, y))) {
                    let color = src.pixels[(sy + y) as usize * src.width + (sx + x) as usize];
                    if color != crate::CLEAR { dst.store(r.x + x, r.y + y, color); }
                }
            }
        }

        pub fn blit_parts(dst: &mut Surface, src: &Surface, parts: &[(crate::Clip, (i32, i32))], n: i32) {
            PRIMITIVES.with(|n| n.set(n.get() + 1));
            for &(r, (sx, sy)) in parts {
                for y in r.y..r.y + r.h {
                    for x in r.x..r.x + r.w {
                        let (px, py) = (sx + (x - r.x) / n, sy + (y - r.y) / n);
                        dst.store(x, y, src.pixels[py as usize * src.width + px as usize]);
                    }
                }
            }
        }
    }
}

#[allow(dead_code)] // Gus Kit reads only the chrome's tones, line, and type from bwm's look.
#[path = "../../../userspace/programs/src/bwm/look.rs"]
mod look;
fn chrome() -> &'static look::Look {
    look::active()
}

mod shapes {
    use super::{Clip, Color, Surface, PRIMITIVES};

    pub fn fill_rect(surface: &mut Surface, x: i32, y: i32, w: i32, h: i32, color: Color) {
        PRIMITIVES.with(|n| n.set(n.get() + 1));
        for py in y..y + h {
            for px in x..x + w {
                surface.store(px, py, color);
            }
        }
    }

    pub fn fill_rects(surface: &mut Surface, rects: &[Clip], color: Color) {
        for r in rects { fill_rect(surface, r.x, r.y, r.w, r.h, color); }
    }

    pub fn clear_rects(surface: &mut Surface, rects: &[Clip]) { fill_rects(surface, rects, super::CLEAR); }

    pub fn shade(surface: &mut Surface, x: i32, y: i32, w: i32, h: i32, color: Color, _: u8) { fill_rect(surface, x, y, w, h, color); }

    #[allow(clippy::too_many_arguments)]
    pub fn shade_rounded(surface: &mut Surface, x: i32, y: i32, w: i32, h: i32, _: i32, _: [i32; 4], color: Color, _: u8) {
        fill_rect(surface, x, y, w, h, color);
    }
}
fn union(a: Clip, b: Clip) -> Clip {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    Clip::new(x, y, (a.x + a.w).max(b.x + b.w) - x, (a.y + a.h).max(b.y + b.h) - y)
}

struct CachedFont;
impl CachedFont {
    fn metrics(&self, size: f32) -> Metrics { Metrics { ascender: size } }
}
struct Metrics { ascender: f32 }
mod ttf_font {
    use super::{CachedFont, Color, Surface};
    pub fn draw_text(_: &mut Surface, _: &mut CachedFont, _: &str, _: i32, _: i32, _: f32, _: Color) -> i32 { 0 }
    pub fn text_width(_: &mut CachedFont, _: &str, _: f32) -> i32 { 0 }
}
/// No text is being written here, and there are no fonts to write one in.
#[derive(Clone, Copy)]
struct Text;
impl Text {
    fn bounds(&self, _: i32) -> Clip { unreachable!() }
    fn frame(&self, _: i32) -> Clip { unreachable!() }
    fn caret(&self) -> Option<Clip> { unreachable!() }
    fn selected(&self) -> Vec<Clip> { unreachable!() }
}
mod text {
    pub const PAD: i32 = 6;
    pub struct Face { pub name: &'static str, pub drawn: std::cell::RefCell<super::CachedFont> }
    #[derive(Default)]
    pub struct Faces;
    impl Faces { pub fn list(&self) -> &[Face] { &[] } }
}
/// Nobody pulls at anything here.
mod jiggle {
    use super::{living::{Kind, Living}, view::View, Clip, Color, Point, Surface};
    #[allow(dead_code)] // The pointers' own code fills it in; the app reads it.
    pub struct Pull { pub owner: u8, pub press: Point, pub at: Point }
    pub const OWN: u8 = u8::MAX;
    #[derive(Default)]
    pub struct Jiggle { region: Option<Clip> }
    impl Jiggle {
        pub fn kinds(&self) -> impl Iterator<Item = Kind> { std::iter::empty() }
        pub fn prepare(&mut self, _: &mut Living) -> Result<(), String> { Ok(()) }
        pub fn draw(&self, _: &mut Surface, _: Clip, _: Point) { assert!(self.region.is_none()) }
        pub fn draw_drops(&self, _: &mut Surface, _: &View, _: std::time::Instant, _: impl Fn(u8) -> Color) {}
    }
}
/// And nothing flows.
mod slosh {
    use super::{living::{Kind, Living}, screen::Screen, view::View, Clip, Point, Surface};
    #[derive(Default)]
    pub struct Slosh;
    impl Slosh {
        pub fn flows(&self, _: Kind, _: u8) -> bool { false }
        pub fn prepare(&mut self, _: &mut Living, _: &Screen, _: &View) -> Result<(), String> { Ok(()) }
        pub fn draw(&self, _: &mut Surface, _: Kind, _: &[Clip], _: Point) -> bool { false }
    }
}
fn draw_label(
    _: &mut Surface,
    _: Option<&mut CachedFont>,
    _: f32,
    _: &str,
    _: i32,
    _: Clip,
    _: Color,
) -> i32 {
    0
}
struct MenuBar;
impl MenuBar {
    fn draw(&self, _: &mut Surface, _: &Theme) {}
}
struct Picker;
impl Picker {
    fn draw(&self, _: &mut Surface, _: &Theme) {}
}

const NAMES: [&str; 11] = ["pencil", "brush", "line", "rectangle", "circle", "fill", "eraser", "text", "pull", "polygon", "select"];
const SELECT: usize = 10;
const TEXT: usize = 7;
const ERASER: usize = 6;
const PULL: usize = 8;
const WIDTH: usize = 800;
const HEIGHT: usize = 424;
/// A window that shows the whole image, and is no smaller than the smallest client, which the
/// picker is laid out to fit.
fn window_size() -> (usize, usize) {
    let layout = Layout::new(1, dimensions::MIN_WIDTH, dimensions::MIN_HEIGHT);
    let (x, y) = (layout.view.x as usize, layout.view.y as usize);
    ((WIDTH + x).max(dimensions::MIN_WIDTH as usize), (HEIGHT + y).max(dimensions::MIN_HEIGHT as usize))
}
struct App {
    layout: Layout,
    view: view::View,
    screen: screen::Screen,
    progress: progress::Progress,
    damage: Option<Clip>,
    tool: usize,
    widths: [i32; 11],
    styles: [Option<canvas::shape::Style>; 11],
    polygon: Option<polygon::Polygon>,
    hue: u16,
    sat: u8,
    val: u8,
    selected_color: Option<[u8; 3]>,
    recent: [[u8; 3]; 8],
    image: Drawing,
    select: select::Select,
    hands: Vec<(Id, Thing)>,
    texture: u8,
    living: living::Living,
    jiggle: jiggle::Jiggle,
    slosh: slosh::Slosh,
    stroke: Option<Vec<Point>>,
    text: Option<Text>,
    faces: text::Faces,
    font: usize,
    letters: usize,
    palette: Option<(u16, Surface)>,
    controls: Option<(panel::Controls, Surface)>,
    picker: Option<Picker>,
    panel: Panel,
    cursors: cursors::Cursors,
}

impl App {
    /// The drawing at true size, with its middle at the view's upper left corner.
    fn new(image: Drawing) -> Self {
        let (w, h) = window_size();
        let layout = Layout::new(1, w as u32, h as u32);
        let mut view = view::View::new(Clip::new(layout.view.x, layout.view.y, layout.view.w, layout.view.h), 1);
        view.start_at((0, 0));
        Self {
            layout,
            view,
            screen: screen::Screen::default(),
            progress: progress::Progress::default(),
            damage: None,
            tool: 0,
            widths: [1, 5, 1, 1, 1, 1, 5, 1, 1, 1, 1],
            styles: Default::default(),
            polygon: None,
            hue: 0,
            sat: 0,
            val: 0,
            selected_color: None,
            recent: [[0; 3]; 8],
            image,
            select: select::Select::default(),
            hands: Vec::new(),
            texture: 0,
            living: living::Living::default(),
            jiggle: jiggle::Jiggle::default(),
            slosh: slosh::Slosh,
            stroke: None,
            text: None,
            faces: text::Faces,
            font: 0,
            letters: 0,
            palette: None,
            controls: None,
            picker: None,
            panel: Panel::new(&layout),
            cursors: cursors::Cursors::default(),
        }
    }

    fn canvas(&self) -> &Drawing { &self.image }
    fn selected(&self) -> Option<Id> { self.select.id }
    fn shown(&self, id: Id) -> Option<&Thing> { self.hands.iter().find(|(held, _)| *held == id).map(|(_, thing)| thing).or_else(|| self.image.thing(id).map(|thing| &**thing)) }
    /// Have all that the view shows made, and tell which parts of the window that changes.
    fn show(&mut self) -> Option<Clip> {
        let mut damage = Vec::new();
        loop {
            damage.extend(self.screen.follow(&self.image, self.hands.clone(), &self.view).unwrap());
            if !self.screen.is_behind() { return damage.into_iter().reduce(union); }
        }
    }
    /// The open dialog draws itself through the toolkit, outside these pixel checks.
    fn draw_modal(&self, _: &mut Surface, _: &Theme) {}
    /// So do the tabs, the status line, the zoom's control, the buttons, the popover's panel, and the tooltip.
    fn draw_status(&self, _: &mut Surface, _: &Theme) {}
    fn draw_tabs(&self, _: &mut Surface, _: &Theme) {}
    fn draw_zoom(&self, _: &mut Surface, _: Option<&mut CachedFont>, _: &Theme, _: (Color, Color)) {}
    fn draw_way_back(&self, _: &mut Surface, _: Color) {}
    fn draw_controls(&self, _: &mut Surface, _: &Theme) {}
    fn draw_popover(&self, _: &mut Surface, _: &Theme) {}
    fn draw_people(&self, _: &mut Surface, _: &Theme) {}
    fn draw_tooltip(&self, _: &mut Surface, _: &Theme) {}
}

fn window() -> Surface {
    let (width, height) = window_size();
    Surface::new(width, height, libgfx::surface::Format::BGRX).unwrap()
}
/// Draw a frame: all of the window, or the parts of it that `damage` names and that the drawing changed.
fn render(surface: &mut Surface, app: &mut App) {
    let news = app.show();
    app.damage = app.damage.map(|damage| news.into_iter().fold(damage, union));
    paint::render(surface, app, &MenuBar, &mut None, 14.0).unwrap();
    assert!(!surface.pixels.contains(&CLEAR), "a hole shows");
}
/// The window as it is when nothing of it was there before.
fn from_scratch(app: &mut App) -> Surface {
    let kept = std::mem::take(&mut app.screen);
    let mut whole = window();
    let damage = app.damage.take();
    render(&mut whole, app);
    (app.screen, app.damage) = (kept, damage);
    whole
}

fn assert_canvas(surface: &Surface, app: &App, canvas: &Canvas) {
    let (left, top) = (app.layout.view.x as usize, app.layout.view.y as usize);
    for (y, row) in canvas.pixels().chunks_exact(WIDTH * 3).enumerate() {
        for (x, rgb) in row.chunks_exact(3).enumerate() {
            assert_eq!(
                surface.pixels[(y + top) * surface.width + left + x],
                Color::rgb(rgb[0], rgb[1], rgb[2]),
                "canvas pixel ({x},{y})"
            );
        }
    }
}
/// The part of a drawing that the window shows.
fn part(drawing: &Drawing) -> Canvas { drawing.part(Area::new(0, 0, WIDTH as i32, HEIGHT as i32)) }

/// The image once the button is released.
fn finished(app: &App) -> Canvas {
    let panel::Chosen { tool, width, style, .. } = app.chosen();
    let mut done = app.image.clone();
    for op in collab::stroke(tool, width, style, app.paint(), app.stroke.as_ref().unwrap()) { done.act_alone(&op); }
    part(&done)
}

/// A dot that comes to the next cell in one frame is gone from the one before, although the picture of it has not all that
/// the two cells show together.
#[test]
fn a_dot_that_moves_leaves_nothing_behind() {
    use canvas::shape::Style;
    for (from, by) in [((44, 44), (48, 0)), ((44, 44), (0, 48)), ((100, 60), (-60, 0)), ((300, 200), (70, 40))] {
        let mut image = Drawing::default();
        for op in collab::stroke(1, 1, Style::Outline, Paint::plain([20, 60, 220]), &[from]) { image.act_alone(&op); }
        let dot = image.shows(from, 0).unwrap();
        let mut app = App::new(image);
        let mut kept = window();
        render(&mut kept, &mut app);
        app.hands = vec![(dot, app.image.thing(dot).unwrap().moved(by))];
        app.damage = Some(app.view.window);
        render(&mut kept, &mut app);
        app.image.act_alone(&DrawOp::Change { thing: dot, change: Change::Place { to: app.hands[0].1.place(), shift: by } });
        assert_canvas(&kept, &app, &part(&app.image));
    }
}
/// A selected thing in hand shows as it will be, and a frame that redraws only what the hand changed shows all of it:
/// what the thing leaves, what it covers now, what moves in it, and the marks round it.
#[test]
fn a_thing_in_hand_and_its_marks_redraw_what_they_cover() {
    use canvas::shape::Style;
    let mut image = Drawing::default();
    let slime = Paint { texture: 10, color: [60, 200, 80] };
    let brick = Paint { texture: 4, color: [180, 60, 40] };
    for op in [collab::stroke(3, 1, Style::Filled, brick, &[(300, 60), (500, 300)]), collab::stroke(9, 6, Style::Both, slime, &[(100, 60), (240, 90), (200, 220), (80, 180)]),
        collab::stroke(1, 15, Style::Outline, Paint::plain([20, 60, 220]), &[(60, 100), (420, 160), (600, 90)])].concat() { image.act_alone(&op); }
    let star = image.shows((150, 80), 0).unwrap();
    for percent in [100.0, 40.0, 300.0] {
        let mut app = App::new(image.clone());
        app.tool = SELECT;
        app.view.show((300, 160), percent);
        let mut kept = window();
        render(&mut kept, &mut app);
        let mut plain = kept.pixels.clone();
        for step in 0..14 {
            let before = app.marks_bounds();
            app.select.id = (step < 12).then_some(star);
            app.hands = match step {
                0 | 12 | 13 => Vec::new(),
                _ => {
                    let thing = app.image.thing(star).unwrap();
                    let grip = [select::Grip::Move, select::Grip::Pull(1, 1), select::Grip::Pull(-1, 0), select::Grip::Point(2)][step / 3];
                    let by = (step as i32 * 37 - 60, step as i32 * 11 - 20);
                    vec![(star, thing.changed(&select::moved(thing, grip, by, step % 2 == 0)).unwrap())]
                }
            };
            // The last step moves it for good.
            if step == 13 { app.image.act_alone(&DrawOp::Change { thing: star, change: Change::Place { to: Area::new(500, 200, 90, 90), shift: (0, 0) } }); }
            app.damage = Some(before.into_iter().chain(app.marks_bounds()).reduce(union).unwrap_or(Clip::new(0, 0, 1, 1)));
            render(&mut kept, &mut app);
            let whole = from_scratch(&mut app);
            assert!(kept.pixels == whole.pixels, "{percent}%, step {step}: a frame that redraws {:?} misses a change", app.damage);
            assert!(plain != kept.pixels, "{percent}%, step {step}: nothing shows");
            plain.clone_from(&kept.pixels);
        }
    }
}

/// A text keeps its pixels on the graphics card while it moves, and is made in each size while it is resized. In every step
/// the window shows it as at first sight, alone and with something over and under it, plain, with slime, and with lava, and
/// at rest exactly as it is once it is let go.
#[test]
fn a_text_in_hand_shows_as_at_first_sight() {
    use canvas::shape::Style;
    let levels: Vec<u8> = (0..90).flat_map(|y| (0..330).map(move |x| match (x * 3 + y) % 101 { n @ 0..15 => n as u8, 15..38 => 15, n @ 38..53 => 53 - n as u8, _ => 0 })).collect();
    for (texture, among, percent) in [(0, false, 100.0), (0, true, 100.0), (10, false, 100.0), (9, true, 230.0), (0, true, 40.0), (10, true, 40.0), (0, false, 24.0)] {
        let mut image = Drawing::default();
        let rect = |at: Point, color: [u8; 3]| collab::stroke(3, 1, Style::Filled, Paint::plain(color), &[at, (at.0 + 70, at.1 + 50)]);
        if among { for op in rect((90, 50), [230, 200, 60]) { image.act_alone(&op); } }
        image.act_alone(&DrawOp::Letters { gesture: 1, part: 0, paint: Paint { texture, color: [40, 90, 210] }.into(), area: Area::new(20, 40, 330, 90), coverage: libcollab::coverage::pack(&levels).into() });
        if among { for op in rect((200, 80), [180, 60, 60]) { image.act_alone(&op); } }
        let text = image.around((21, 41)).unwrap();
        let mut app = App::new(image);
        app.tool = SELECT;
        app.view.show((200, 100), percent);
        app.select.id = Some(text);
        let mut kept = window();
        render(&mut kept, &mut app);
        for step in 1..14 {
            let before = app.marks_bounds();
            let thing = app.image.thing(text).unwrap();
            let grip = if (6..10).contains(&step) { select::Grip::Pull(1, 1) } else { select::Grip::Move };
            let change = select::moved(thing, grip, (step * 29 - 90, step * 13 - 40), false);
            app.hands = vec![(text, thing.changed(&change).unwrap())];
            // In the middle of a drag the graphics card runs out of room.
            if among && step == 3 { app.screen = app.screen.again(); }
            app.damage = Some(before.into_iter().chain(app.marks_bounds()).reduce(union).unwrap());
            render(&mut kept, &mut app);
            let whole = from_scratch(&mut app);
            assert!(kept.pixels == whole.pixels, "texture {texture}, {among}, {percent}%, step {step}");
            if step != 9 && step != 13 { continue; }
            std::thread::sleep(std::time::Duration::from_millis(100));
            render(&mut kept, &mut app);
            // Let go: that is the drawing now.
            app.image.act_alone(&DrawOp::Change { thing: text, change });
            app.hands.clear();
            let whole = from_scratch(&mut app);
            assert!(kept.pixels == whole.pixels, "texture {texture}, {among}, {percent}%, step {step}: at rest");
        }
    }
}

/// However the view got there, over what it had shown before and from which zoom, the window shows the drawing as it does
/// at first sight: each pixel of the drawing as a square of the zoom's size, or, from far off, as small as it is there.
#[test]
fn every_way_to_a_view_shows_the_same() {
    use canvas::shape::Style;
    let mut image = Drawing::default();
    let slime = Paint { texture: 10, color: [60, 200, 80] };
    let brick = Paint { texture: 4, color: [180, 60, 40] };
    for op in [collab::stroke(3, 1, Style::Filled, brick, &[(-700, -400), (90, 300)]), collab::stroke(4, 6, Style::Both, slime, &[(300, 60), (500, 200)]),
        collab::stroke(1, 1, Style::Outline, Paint::plain([20, 60, 220]), &[(-900, 100), (420, 160), (1600, -90)]),
        collab::stroke(6, 40, Style::Outline, Paint::plain([255; 3]), &[(-300, -300), (400, 300)])].concat() { image.act_alone(&op); }
    for base in [None, Some(Paint { texture: 9, ..slime }), Some(Paint { texture: 7, color: [230, 220, 180] })] {
        if let Some(base) = base { image.act_alone(&DrawOp::Fill { gesture: 0, at: (5000, 5000), paint: base.into() }); }
        assert_eq!(image.base(), base.unwrap_or(Paint::plain([255; 3])));
        let mut app = App::new(image.clone());
        let mut kept = window();
        render(&mut kept, &mut app);
        let mut before = kept.pixels.clone();
        for (step, percent) in [100.0, 100.0, 230.0, 1600.0, 1600.0, 90.0, 50.0, 48.0, 25.0, 12.0, 5.0, 5.0, 33.0, 400.0].into_iter().enumerate() {
            let step = step as i32;
            app.view.show((-250 + step * 53, 200 - step * 37), percent);
            app.damage = None;
            render(&mut kept, &mut app);
            // The view was moved a little, from where it showed something else.
            app.view.slide(-37 + step * 9, 61 - step * 5);
            app.damage = None;
            render(&mut kept, &mut app);
            let whole = from_scratch(&mut app);
            assert!(kept.pixels == whole.pixels, "{percent}%, step {step}, {base:?}: not as at first sight");
            assert!(before != kept.pixels, "{percent}%, step {step}: nothing changed");
            before.clone_from(&kept.pixels);
            if percent < 100.0 { continue; }
            let (w, area) = (app.view.window, app.view.area());
            let there = app.image.part(area);
            for (x, y) in (w.y + 40..w.y + w.h).step_by(7).flat_map(|y| (w.x..w.x + w.w).step_by(5).map(move |x| (x, y))) {
                let p = app.view.place(x, y);
                let (px, py) = ((p.0 - area.x) as usize, (p.1 - area.y) as usize);
                if there.cell(py * area.w as usize + px).0 != 0 { continue; }
                let c = there.color(px, py);
                assert_eq!(kept.pixels[y as usize * kept.width + x as usize], Color::rgb(c[0], c[1], c[2]), "{percent}%: {p:?}");
            }
        }
    }
}

#[test]
fn canvas_redraw_keeps_primitive_and_copy_bounds() {
    let mut seed = 1u32;
    let pixels: Vec<u8> = (0..WIDTH * HEIGHT).flat_map(|_| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let [r, g, b, _] = seed.to_le_bytes();
        [r, g, b]
    }).collect();
    let mut app = App::new(Drawing::on_paper(&Canvas::from_pixels(WIDTH, HEIGHT, &pixels).unwrap()));
    let mut surface = window();
    render(&mut surface, &mut app);
    assert!(
        PRIMITIVES.with(Cell::get) > 300_000,
        "fixture must exercise a busy image"
    );

    app.stroke = Some(vec![(200, 200)]);
    render(&mut surface, &mut app);
    app.stroke.as_mut().unwrap().push((201, 200));
    PRIMITIVES.with(|n| n.set(0));
    BLITS.with(|n| n.set(0));
    render(&mut surface, &mut app);

    let emitted = PRIMITIVES.with(Cell::get);
    assert!(
        emitted <= 32,
        "pointer movement emitted {emitted} primitives"
    );
    assert_eq!(
        BLITS.with(Cell::get),
        2,
        "one palette copy and one canvas copy"
    );
    assert_canvas(&surface, &app, &finished(&app));

    app.stroke = None;
    render(&mut surface, &mut app);
    assert_canvas(&surface, &app, &part(&app.image));
}

#[test]
fn picker_pixels_and_reuse_cover_every_bar_and_square_pixel() {
    let mut app = App::new(Drawing::default());
    app.panel.open(Well::Color, &app.layout, Theme::active());
    let mut surface = window();
    assert!(app.palette.is_none());

    // Independent integer HSV formula for pixel-by-pixel verification.
    let rgb = |h: u16, s: u32, v: u32| {
        let h = u32::from(h % 360);
        let f = (h % 60) * 6;
        let p = v * (255 - s) / 255;
        let q = v * (255 - s * f / 360) / 255;
        let t = v * (255 - s * (360 - f) / 360) / 255;
        let [r, g, b] = match h / 60 {
            0 => [v, t, p],
            1 => [q, v, p],
            2 => [p, v, t],
            3 => [p, q, v],
            4 => [t, p, v],
            _ => [v, p, q],
        };
        Color::rgb(r as u8, g as u8, b as u8)
    };
    for hue in [0, 120, 241] {
        app.hue = hue;
        render(&mut surface, &mut app);
        surface.wait().unwrap();
        let Layout { hue: bar, sv, .. } = app.layout;
        // A knob covers its square of each.
        let knobs = [app.layout.hue_knob(hue), app.layout.shade_knob(app.sat, app.val)];
        assert!(knobs.iter().all(|k| k.w > 0 && k.w == k.h) && knobs[0].intersection(bar) == knobs[0] && knobs[1].intersection(sv) == knobs[1],
            "the knobs stay inside: {knobs:?}");
        let bare = |x: usize, y: usize| !knobs.iter().any(|k| k.contains(x as i32, y as i32));
        // The bar has a column for each of the 360 hues, and the square is square.
        assert!(bar.w >= 360 && bar.h > 0 && sv.w == sv.h && sv.w > 0);
        let (w, h, side) = (bar.w as usize, bar.h as usize, sv.w as usize);
        for y in 0..h {
            for x in (0..w).filter(|x| bare(bar.x as usize + x, bar.y as usize + y)) {
                assert_eq!(
                    surface.pixels[(bar.y as usize + y) * surface.width + bar.x as usize + x],
                    rgb((x * 360 / w) as u16, 255, 255)
                );
            }
        }
        for y in 0..side {
            for x in (0..side).filter(|x| bare(sv.x as usize + x, sv.y as usize + y)) {
                assert_eq!(
                    surface.pixels[(sv.y as usize + y) * surface.width + sv.x as usize + x],
                    rgb(hue, (x * 255 / side) as u32, ((side - 1 - y) * 255 / side) as u32)
                );
            }
        }
        let saved = surface.pixels.clone();
        PIXELS.with(|n| n.set(0));
        render(&mut surface, &mut app);
        assert_eq!(surface.pixels, saved, "cached redraw changed the picture");
        assert_eq!(
            PIXELS.with(Cell::get),
            0,
            "unchanged picker was rasterized before the input commit"
        );
    }
}

/// At twice the scale the window shows all of it twice as large, the drawing too, and a knob and a swatch show the color
/// that a press there picks.
#[test]
fn twice_the_scale_is_twice_as_large() {
    let mut image = Drawing::default();
    for op in [collab::stroke(1, 11, canvas::shape::Style::Outline, Paint { texture: 4, color: [200, 40, 40] }, &[(-90, 60), (300, 200), (700, 90)]),
        collab::stroke(3, 1, canvas::shape::Style::Filled, Paint { texture: 10, color: [60, 200, 80] }, &[(80, 260), (420, 330)])].concat() { image.act_alone(&op); }
    for well in [Well::Color, Well::Texture] {
        let [one, two] = [1, 2].map(|scale| {
            let mut app = App::new(image.clone());
            let (w, h) = window_size();
            app.layout = Layout::new(scale as u32, w as u32 * scale as u32, h as u32 * scale as u32);
            let l = app.layout;
            app.view = view::View::new(Clip::new(l.view.x, l.view.y, l.view.w, l.view.h), scale);
            app.view.start_at((0, 0));
            app.panel = Panel::new(&l);
            app.panel.open(well, &l, Theme::active());
            (app.hue, app.sat, app.val) = (120, 200, 150);
            let mut fb = Surface::new(w * scale as usize, h * scale as usize, libgfx::surface::Format::BGRX).unwrap();
            render(&mut fb, &mut app);
            if well == Well::Color {
                let at = |r: Rect| fb.pixels[(r.y + r.h / 2) as usize * fb.width + (r.x + r.w / 2) as usize];
                let rgb = |c: [u8; 3]| Color::rgb(c[0], c[1], c[2]);
                assert_eq!((at(l.hue_knob(120)), at(l.shade_knob(200, 150))), (rgb([0, 255, 0]), rgb(app.color())));
                for i in 0..l.presets.len() { assert_eq!(at(l.presets[i]), rgb(node::preset(i))); }
            }
            (app.layout, fb)
        });
        let ((l, one), (_, two)) = (one, two);
        // The hue's bar and the shades have a color for each device pixel.
        let fine = |x: usize, y: usize| well == Well::Color && [l.hue, l.sv].iter().any(|r| r.contains(x as i32, y as i32));
        for (x, y) in (0..one.height).flat_map(|y| (0..one.width).map(move |x| (x, y))).filter(|&(x, y)| !fine(x, y)) {
            let small = one.pixels[y * one.width + x];
            assert!([(0, 0), (1, 0), (0, 1), (1, 1)].iter().all(|(i, j)| two.pixels[(2 * y + j) * two.width + 2 * x + i] == small), "({x}, {y})");
        }
    }
}

/// Carry what `from` has to say to `to`, whose connection `from` is.
fn carry(from: &mut collab::Core, conn: u32, to: &mut collab::Core, back: u32) {
    struct Wire<'a>(&'a mut collab::Core, u32);
    impl libcollab::queue::Transport for Wire<'_> {
        type Error = ();
        fn send(&mut self, _: u32, bytes: &[u8]) -> Result<usize, libcollab::queue::SendError<()>> {
            self.0.receive(self.1, bytes);
            Ok(bytes.len())
        }
    }
    while from.pending(conn) { from.flush(conn, &mut Wire(to, back)); }
}

#[test]
fn another_s_pointer_and_stroke_redraw_what_they_cover_and_rest_when_still() {
    use libcollab::wire::Presence;
    use std::time::{Duration, Instant};
    let mut image = Canvas::new(WIDTH, HEIGHT);
    image.brush(&[(10, 10), (700, 400)], 21, [90, 200, 30]);
    let image = Drawing::on_paper(&image);
    let mut app = App::new(image.clone());
    let mut host = collab::Core::host("Father", image);
    let mut guest = collab::Core::join("Child");
    host.connect(7);
    for _ in 0..4 { carry(&mut guest, 1, &mut host, 7); carry(&mut host, 7, &mut guest, 1); }
    let start = Instant::now();
    let mut kept = window();
    render(&mut kept, &mut app);
    let blue = |at, points: &[Point], tool| Presence { at, tool, width: 21, style: 0, paint: Paint::plain([0, 0, 255]).into(), points: points.to_vec(), held: None };
    let corner = Some((799, 423));
    // When it comes, what it says, and whether a frame then changes something.
    let news = [
        (0, Some(blue(Some((50, 60)), &[], 1)), true),
        (40, Some(blue(Some((90, 60)), &[(50, 60), (90, 60)], 1)), true),
        (60, None, true), // Half way there.
        (80, Some(blue(Some((90, 90)), &[(50, 60), (90, 60), (90, 90)], 1)), true),
        (120, Some(blue(corner, &[(90, 60), (300, 200)], 4)), true),
        (160, Some(blue(corner, &[], 1)), true),
        (400, None, false), // It got there with the last message.
        (500, None, false),
        (2900, None, false),
        (3300, None, true),
        (3600, None, true),
        (3700, None, false),
        (4000, Some(blue(Some((5, 5)), &[], 6)), true),
        (4100, Some(Presence::default()), true),
        (4200, None, true),
        (4500, None, true),
        (4600, None, false),
    ];
    for (ms, presence, changes) in news {
        if let Some(presence) = presence { guest.show(presence); carry(&mut guest, 1, &mut host, 7); carry(&mut host, 7, &mut guest, 1); }
        let damage = app.cursors.step(start + Duration::from_millis(ms), &mut host.model, &app.view, |name| 7 * name.len() as i32);
        assert_eq!(damage.is_some(), changes, "{ms} ms: {damage:?}");
        // The window wakes for the next frame of a glide or a fade, once for the start of the fade,
        // and for nothing when nothing moves.
        let due = match ms { 400 | 500 | 2900 => Some(3160 - ms), 3600 | 3700 | 4500 | 4600 => None, _ => Some(16) };
        assert_eq!(app.cursors.wake(start + Duration::from_millis(ms)), due.map(Duration::from_millis), "{ms} ms");
        if damage.is_some() {
            app.damage = damage;
            render(&mut kept, &mut app);
        }
        let whole = from_scratch(&mut app);
        assert!(kept.pixels == whole.pixels, "{ms} ms: a frame that redraws {damage:?} misses a change");
    }
    // Outside the view it is an arrow at the edge, which leads to it, and which stays there while the view moves on.
    guest.show(blue(Some((-4000, 200)), &[], 1));
    carry(&mut guest, 1, &mut host, 7); carry(&mut host, 7, &mut guest, 1);
    for (ms, by) in [(4700, 0), (4900, 0), (9000, 0), (9100, 30)] {
        app.view.slide(by, 0);
        let damage = app.cursors.step(start + Duration::from_millis(ms), &mut host.model, &app.view, |name| 7 * name.len() as i32);
        let (_, arrow) = app.cursors.arrows().next().expect("an arrow");
        assert!(arrow.x <= app.view.window.x + 4 && app.cursors.pointed((arrow.x + arrow.w / 2, arrow.y + arrow.h / 2)) == Some((-4000, 200)));
        app.damage = Some(damage.unwrap_or(Clip::new(0, 0, 1, 1)));
        render(&mut kept, &mut app);
        assert!(kept.pixels == from_scratch(&mut app).pixels, "{ms} ms: an arrow");
    }
    assert_eq!(app.cursors.wake(start + Duration::from_millis(9200)), None, "an arrow at rest asks for nothing");
    app.view.start_at((0, 0));
    // A pointer goes with its person, and none of this is in the drawing or in its log.
    guest.show(blue(Some((9, 9)), &[], 0));
    carry(&mut guest, 1, &mut host, 7);
    assert!(app.cursors.step(start + Duration::from_secs(9), &mut host.model, &app.view, |_| 0).is_some());
    host.closed(7, "disconnected");
    assert!(app.cursors.step(start + Duration::from_secs(9), &mut host.model, &app.view, |_| 0).is_some());
    app.damage = None;
    render(&mut kept, &mut app);
    assert_canvas(&kept, &app, &part(&app.image));
    assert!(host.model.peer.log().is_empty() && host.model.canvas.state() == app.image.state());
}

/// A polygon that somebody leaves open hides no pen and no eraser, whoever holds it.
#[test]
fn an_unfinished_shape_hides_nobody_s_pen() {
    use libcollab::wire::Presence;
    let corners = [(100, 40), (600, 60), (560, 380), (80, 300)];
    let path = [(200, 100), (420, 180), (300, 260)];
    let sent = |tool: usize, width: i32, texture, color, points: &[Point]| Presence {
        at: None, tool: tool as u8, width: width as u8, style: 1, paint: Paint { texture, color }.into(), points: points.to_vec(), held: None,
    };
    let blue = [20, 60, 230];
    for (mine, (tool, texture)) in [true, false].into_iter().flat_map(|mine| [(0, 0), (1, 1), (1, 3), (1, 4), (1, 10), (6, 0)].map(|pen| (mine, pen))) {
        // The canvas has the pen's own paint already, so what the polygon would hide is no change of it.
        let paint = Paint { texture, color: [220, 40, 50] };
        let ink = if tool == ERASER { Paint::plain([255; 3]) } else { paint };
        let mut image = Drawing::default();
        for op in collab::stroke(1, 21, canvas::shape::Style::Filled, ink, &path[..2]) { image.act_alone(&op); }
        let mut app = App::new(image.clone());
        let mut host = collab::Core::host("Father", image);
        let mut guest = collab::Core::join("Child");
        host.connect(7);
        for _ in 0..4 { carry(&mut guest, 1, &mut host, 7); carry(&mut host, 7, &mut guest, 1); }
        let r = app.view.window;
        app.styles = [Some(canvas::shape::Style::Filled); 11];
        app.widths = [21; 11];
        if mine {
            (app.tool, app.texture, app.selected_color, app.stroke) = (tool, texture, Some(paint.color), Some(path.to_vec()));
            guest.show(sent(9, 1, 0, blue, &corners));
        } else {
            (app.tool, app.selected_color, app.stroke) = (9, Some(blue), Some(corners.to_vec()));
            guest.show(sent(tool, 21, texture, paint.color, &path));
        }
        carry(&mut guest, 1, &mut host, 7);
        app.cursors.step(std::time::Instant::now(), &mut host.model, &app.view, |_| 0);
        let mut shown = window();
        render(&mut shown, &mut app);
        let pixel = |x: i32, y: i32| shown.pixels[(r.y + y) as usize * shown.width + (r.x + x) as usize];
        let whole = (0..WIDTH as i32, 0..HEIGHT as i32);
        let rows = canvas::shape::stroke(&path, 21, ink, &whole);
        assert!(rows.iter().map(|(_, x)| x.len()).sum::<usize>() > 5000);
        let hidden = |c: Color| c == Color::rgb(blue[0], blue[1], blue[2]);
        for (x, y) in rows.iter().flat_map(|(y, x)| x.clone().map(move |x| (x, *y))) {
            let c = ink.fill(x, y);
            // What moves shows a shade of its color.
            assert!(if texture == 10 { !hidden(pixel(x, y)) } else { pixel(x, y) == Color::rgb(c[0], c[1], c[2]) }, "tool {tool}, texture {texture}, mine {mine}: ({x}, {y})");
        }
        assert!(hidden(pixel(500, 300)), "the polygon shows round it");
    }
}

#[test]
fn only_what_moves_asks_for_frames_and_each_shows_all_of_it() {
    use std::time::{Duration, Instant};
    let brick = Paint { texture: 4, color: [180, 60, 40] };
    let slime = Paint { texture: 10, color: [60, 200, 80] };
    let mut image = Drawing::default();
    image.act_alone(&collab::stroke(3, 1, canvas::shape::Style::Filled, brick, &[(300, 20), (500, 200)])[0]);
    let mut app = App::new(image);
    app.texture = 9;
    let start = Instant::now();
    let mut kept = window();
    render(&mut kept, &mut app);
    assert!(app.moving().is_empty() && !app.living.away(start, || false), "a still canvas asks for no frame");
    // An area of a texture under the pointer, then lava on the canvas, then both.
    let wall = Some(vec![(100, 100), (240, 330)]);
    for (step, (image, stroke, tool, texture)) in [
        (None, wall.clone(), 3, 5), (None, Some(vec![(100, 100), (90, 150)]), 4, 8), (None, wall.clone(), 3, 9), (None, wall, 1, 10),
        (Some(slime), None, 1, 9), (Some(Paint { texture: 9, ..slime }), Some(vec![(280, 180), (420, 260)]), 1, 10), (None, Some(vec![(420, 210)]), 6, 9),
    ].into_iter().enumerate() {
        if let Some(paint) = image { app.image.act_alone(&collab::stroke(4, 1, canvas::shape::Style::Filled, paint, &[(420, 210), (520, 210)])[0]); }
        (app.stroke, app.tool, app.texture, app.widths, app.styles) = (stroke, tool, texture, [21; 11], [Some(canvas::shape::Style::Filled); 11]);
        app.damage = None;
        app.living.advance(start + Duration::from_secs(step as u64));
        render(&mut kept, &mut app);
        let shown = kept.pixels.clone();
        let moving = app.moving();
        assert_eq!(moving.is_empty(), texture < 9, "step {step}");
        if moving.is_empty() { continue; }
        // The next moment: a frame of only what moves is the frame of everything.
        assert!(app.living.advance(start + Duration::from_millis(step as u64 * 1000 + 500)));
        app.living.frames = living::cover(moving, 4);
        render(&mut kept, &mut app);
        let whole = from_scratch(&mut app);
        assert!(kept.pixels == whole.pixels, "step {step}: a frame of what moves misses a change");
        assert!(kept.pixels != shown, "step {step}: nothing moved");
    }
    // Lava and slime in many pieces, one across the other, show just what they do drawn piece by piece.
    let mut image = Canvas::new(WIDTH, HEIGHT);
    image.shape(&canvas::shape::Shape::new(3, canvas::shape::Style::Filled, 1, &[(20, 20), (400, 300)]), Paint { texture: 9, ..slime });
    image.shape(&canvas::shape::Shape::new(3, canvas::shape::Style::Filled, 1, &[(300, 120), (700, 400)]), slime);
    for y in 0..9 { image.stroke(&[(30, 30 + y * 40), (690, 60 + y * 40)], 11, Paint { texture: 1, color: [30, 90, 220] }); }
    let mut app = App::new(Drawing::on_paper(&image));
    for moment in [0, 700, 1900] {
        // Without the pictures of the moments before, which a frame can show until it has the ones of this moment.
        app.living = living::Living::default();
        app.living.advance(start);
        app.living.advance(start + Duration::from_millis(moment));
        let mut expected = vec![Color::WHITE; WIDTH * HEIGHT];
        image.each_run(None, |run| expected[run.y * WIDTH + run.x..][..run.width].fill(Color::rgb(run.color[0], run.color[1], run.color[2])));
        for (number, color) in [(1, None), (2, Some(slime.color))] {
            let material = canvas::materials::of(number).unwrap();
            let mut look = material.moment(app.living.frame());
            let mut pieces = 0;
            image.living_runs(|run| if run.material == number {
                pieces += 1;
                assert!(color.is_none_or(|c| c == run.color));
                for x in run.x..run.x + run.width {
                    let c = material.shade(look(x as i32, run.y as i32), run.color);
                    expected[run.y * WIDTH + x] = Color::rgb(c[0], c[1], c[2]);
                }
            });
            assert!(pieces > 1000, "{pieces}");
        }
        app.damage = None;
        render(&mut kept, &mut app);
        let r = app.view.window;
        assert!((0..HEIGHT).all(|y| kept.pixels[(r.y as usize + y) * kept.width + r.x as usize..][..WIDTH] == expected[y * WIDTH..][..WIDTH]), "at {moment} ms");
    }
    // The picture drawn over the canvas is the one that the release draws on it.
    for (tool, texture) in [1, 3, 4].into_iter().flat_map(|tool| (1..9).map(move |texture| (tool, texture))) {
        (app.tool, app.texture, app.stroke, app.damage) = (tool, texture, Some(vec![(620, 60), (700, 90), (660, 120)]), None);
        app.image = Drawing::default();
        render(&mut kept, &mut app);
        assert_canvas(&kept, &app, &finished(&app));
    }
}
