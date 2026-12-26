//! Exercise the retained painter with CPU surfaces at its GPU boundary.
use libbui::{Rect, Theme};
use ::libgfx::color::Color;
use libgfx::surface::Rect as Clip;
use std::cell::Cell;

#[allow(dead_code)] // The painter uses pixel regions and runs, beside the app's editing API.
#[path = "../../../userspace/programs/src/guskit/canvas.rs"]
mod canvas;
use canvas::{Canvas, Point};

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
use panel::Panel;
#[path = "../../../userspace/programs/src/guskit/stroke.rs"]
mod stroke;
#[allow(dead_code)] // A session's messages move the pointers; the app sends them.
#[path = "../../../userspace/programs/src/guskit/collab.rs"]
mod collab;
#[allow(dead_code)] // The app sends its own presence and measures again in a new font.
#[path = "../../../userspace/programs/src/guskit/cursors.rs"]
mod cursors;
#[allow(dead_code)] // The app's own damage asks where its stroke lies.
#[path = "../../../userspace/programs/src/guskit/paint.rs"]
mod paint;

thread_local! {
    static PRIMITIVES: Cell<usize> = const { Cell::new(0) };
    static BLITS: Cell<usize> = const { Cell::new(0) };
    static PIXELS: Cell<usize> = const { Cell::new(0) };
}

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
            blit_scaled(dst, src, x, y, 1);
        }

        pub fn blit_scaled(dst: &mut Surface, src: &Surface, x: i32, y: i32, scale: i32) {
            PRIMITIVES.with(|n| n.set(n.get() + 1));
            BLITS.with(|n| n.set(n.get() + 1));
            for sy in 0..src.height {
                for sx in 0..src.width {
                    let color = src.pixels[sy * src.width + sx];
                    for dy in 0..scale {
                        for dx in 0..scale {
                            dst.store(
                                x + sx as i32 * scale + dx,
                                y + sy as i32 * scale + dy,
                                color,
                            );
                        }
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
    use super::{Color, Surface, PRIMITIVES};

    pub fn fill_rect(surface: &mut Surface, x: i32, y: i32, w: i32, h: i32, color: Color) {
        PRIMITIVES.with(|n| n.set(n.get() + 1));
        for py in y..y + h {
            for px in x..x + w {
                surface.store(px, py, color);
            }
        }
    }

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

const NAMES: [&str; 7] = ["pencil", "brush", "line", "rectangle", "circle", "fill", "eraser"];
const WIDTH: usize = 800;
const HEIGHT: usize = 424;
/// A window that shows the whole image, and is no smaller than the smallest client, which the
/// picker is laid out to fit.
fn window_size() -> (usize, usize) {
    let layout = Layout::new(1, dimensions::MIN_WIDTH, dimensions::MIN_HEIGHT);
    let (x, y, margin) = (layout.canvas_x as usize, layout.canvas_y as usize, layout.margin as usize);
    ((WIDTH + x + margin).max(dimensions::MIN_WIDTH as usize), (HEIGHT + y + margin).max(dimensions::MIN_HEIGHT as usize))
}
struct App {
    layout: Layout,
    damage: Option<Clip>,
    width: usize,
    height: usize,
    tool: usize,
    size: usize,
    hue: u16,
    sat: u8,
    val: u8,
    selected_color: Option<[u8; 3]>,
    recent: [[u8; 3]; 8],
    image: Canvas,
    stroke: Option<Vec<Point>>,
    palette: Option<(u16, Surface)>,
    controls: Option<(panel::Controls, Surface)>,
    canvas_surface: Option<(Canvas, Surface)>,
    picker: Option<Picker>,
    panel: Panel,
    file: Option<std::path::PathBuf>,
    cursors: cursors::Cursors,
}

impl App {
    fn new(image: Canvas) -> Self {
        Self {
            layout: Layout::new(1, dimensions::MIN_WIDTH, dimensions::MIN_HEIGHT),
            damage: None,
            width: WIDTH,
            height: HEIGHT,
            tool: 0,
            size: 0,
            hue: 0,
            sat: 0,
            val: 0,
            selected_color: None,
            recent: [[0; 3]; 8],
            image,
            stroke: None,
            palette: None,
            controls: None,
            canvas_surface: None,
            picker: None,
            panel: Panel::new(&Layout::new(1, dimensions::MIN_WIDTH, dimensions::MIN_HEIGHT)),
            file: None,
            cursors: cursors::Cursors::default(),
        }
    }

    fn canvas(&self) -> &Canvas {
        &self.image
    }
    /// The open dialog draws itself through the toolkit, outside these pixel checks.
    fn draw_modal(&self, _: &mut Surface, _: &Theme) {}
    /// The bars, which no image here needs, draw through the toolkit too.
    fn draw_bars(&self, _: &mut Surface, _: &Theme) {}
    /// So do the status line, the buttons, the popover's panel, and the tooltip.
    fn fit_name(&self, _: Option<&mut CachedFont>, _: f32, name: &str, _: &Theme) -> String {
        name.into()
    }
    fn draw_status(&self, _: &mut Surface, _: i32, _: &Theme) {}
    fn draw_controls(&self, _: &mut Surface, _: &Theme) {}
    fn draw_popover(&self, _: &mut Surface, _: &Theme) {}
    fn draw_tooltip(&self, _: &mut Surface, _: &Theme) {}
}

fn window() -> Surface {
    let (width, height) = window_size();
    Surface::new(width, height, libgfx::surface::Format::BGRX).unwrap()
}
fn render(surface: &mut Surface, app: &mut App) {
    paint::render(surface, app, &MenuBar, &mut None, 14.0).unwrap();
}

fn assert_canvas(surface: &Surface, canvas: &Canvas) {
    let layout = Layout::new(1, dimensions::MIN_WIDTH, dimensions::MIN_HEIGHT);
    let (left, top) = (layout.canvas_x as usize, layout.canvas_y as usize);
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

#[test]
fn canvas_redraw_keeps_primitive_and_copy_bounds() {
    let mut image = Canvas::new(WIDTH, HEIGHT);
    let mut seed = 1u32;
    for pixel in image.pixels_mut().chunks_exact_mut(3) {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        pixel.copy_from_slice(&seed.to_le_bytes()[..3]);
    }
    let mut app = App::new(image);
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
    let expected = app
        .canvas()
        .preview(app.stroke.as_ref().unwrap(), |canvas, points| {
            app.draw_stroke(canvas, points)
        });
    assert_canvas(&surface, &expected);

    app.stroke = None;
    render(&mut surface, &mut app);
    assert_canvas(&surface, app.canvas());
}

#[test]
fn picker_pixels_and_reuse_cover_every_bar_and_square_pixel() {
    let mut app = App::new(Canvas::new(WIDTH, HEIGHT));
    app.panel.open(&app.layout, Theme::active());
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
    image.brush(&[(10, 10), (700, 400)], canvas::Radius::Large, [90, 200, 30]);
    let mut app = App::new(image.clone());
    let mut host = collab::Core::host("Father", image, WIDTH, HEIGHT);
    let mut guest = collab::Core::join("Child");
    host.connect(7);
    for _ in 0..4 { carry(&mut guest, 1, &mut host, 7); carry(&mut host, 7, &mut guest, 1); }
    let (r, (w, h)) = (app.layout.canvas(WIDTH, HEIGHT), window_size());
    let place = cursors::Place { image: (r.x, r.y), view: app.layout.view(w as i32, h as i32), scale: 1 };
    let start = Instant::now();
    let mut kept = window();
    render(&mut kept, &mut app);
    let blue = |at, points: &[(i16, i16)], tool| Presence { at, tool, size: 2, color: [0, 0, 255], points: points.to_vec() };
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
        let damage = app.cursors.step(start + Duration::from_millis(ms), &mut host.model, place, |name| 7 * name.len() as i32);
        assert_eq!(damage.is_some(), changes, "{ms} ms: {damage:?}");
        // The window wakes for the next frame of a glide or a fade, once for the start of the fade,
        // and for nothing when nothing moves.
        let due = match ms { 400 | 500 | 2900 => Some(3160 - ms), 3600 | 3700 | 4500 | 4600 => None, _ => Some(16) };
        assert_eq!(app.cursors.wake(start + Duration::from_millis(ms)), due.map(Duration::from_millis), "{ms} ms");
        let mut whole = window();
        app.damage = None;
        render(&mut whole, &mut app);
        if damage.is_some() {
            app.damage = damage;
            render(&mut kept, &mut app);
        }
        assert!(kept.pixels == whole.pixels, "{ms} ms: a frame that redraws {damage:?} misses a change");
    }
    // A pointer goes with its person, and none of this is in the drawing or in its log.
    guest.show(blue(Some((9, 9)), &[], 0));
    carry(&mut guest, 1, &mut host, 7);
    assert!(app.cursors.step(start + Duration::from_secs(9), &mut host.model, place, |_| 0).is_some());
    host.closed(7, "disconnected");
    assert!(app.cursors.step(start + Duration::from_secs(9), &mut host.model, place, |_| 0).is_some());
    app.damage = None;
    render(&mut kept, &mut app);
    assert_canvas(&kept, app.canvas());
    assert!(host.model.peer.log().is_empty() && host.model.canvas.pixels() == app.canvas().pixels());
}
