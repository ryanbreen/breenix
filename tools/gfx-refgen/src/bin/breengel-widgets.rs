//! Host references for the judged pictures of twelve BreenGL widget and text-entry cases.
//!
//! Each scene repeats its case's widget construction and input sequence
//! (`userspace/programs/src/suite_breengel/widgets.rs`) with the real libbui widget code on the
//! CPU reference raster, then composes the intent frame the guest shows for it
//! (`libs/libbreenix/src/suite_intent.rs`: grey checkerboard, white border, nearest-scaled
//! picture, centred in a 2560x1600 mode). It writes that frame as `OUTPUT/<category>--<case>.png`
//! and prints the SHA-256 of its BGRX bytes, the digest a guest SCREEN record and
//! `docs/suites/frames/screens.json` carry.
//!
//! `breengel-widgets current|fixture OUTPUT` renders with that theme. Under `current` the
//! digests must equal the approvals made before the cases moved to the fixture theme; under
//! `fixture` they are what a guest boot of the cases must capture. The menu cases render only
//! under `fixture`: the menu has changed since those approvals (ruling DEV-645), and under the
//! product's look it draws rounded corners, which the CPU raster lacks.
use gfx_refgen::{
    color::Color,
    shortcut::Shortcut,
    surface::Surface,
    widget::{
        button::Button,
        checkbox::Checkbox,
        file_picker::{FileEntry, FilePicker},
        label::Label,
        menu_bar::{Menu, MenuBar, MenuItem},
        scroll_bar::ScrollBar,
        tab_bar::TabBar,
        text_field::TextField,
    },
    InputState, Key, KeyInput, Rect, Theme,
};
#[path = "../sha256.rs"]
mod sha256;

/// The widget cases' background (`PAPER` in suite_breengel/widgets.rs).
const PAPER: Color = Color::rgb(10, 20, 30);
/// The suite runs its widget cases in the 2560x1600 scale-2 mode.
const SCALE: u32 = 2;
const MODE: [usize; 2] = [2560, 1600];

fn input(x: i32, y: i32, down: bool, pressed: bool, released: bool) -> InputState {
    InputState { time_ms: 0, mouse_x: x, mouse_y: y, mouse_down: down, mouse_pressed: pressed, mouse_released: released }
}
fn hover(x: i32, y: i32) -> InputState { input(x, y, false, false, false) }
fn press(x: i32, y: i32) -> InputState { input(x, y, true, true, false) }
fn release(x: i32, y: i32) -> InputState { input(x, y, false, false, true) }

/// A logical `w` x `h` case surface on the widget background.
fn frame(w: usize, h: usize) -> Surface {
    let mut s = Surface::sized(w * SCALE as usize, h * SCALE as usize, SCALE);
    s.clear(PAPER);
    s
}

fn test_menus() -> Vec<Menu> {
    vec![
        Menu {
            label: b"File",
            items: vec![
                MenuItem::new(b"New", 1, Shortcut::ctrl(b'N')),
                MenuItem::disabled(b"Save", 2, Shortcut::ctrl(b'S')),
                MenuItem::new(b"Save As", 3, Shortcut::ctrl_shift(b'S')),
                MenuItem::separator(),
                MenuItem::new(b"Quit", 4, Shortcut::ctrl(b'Q')),
            ],
        },
        Menu {
            label: b"Edit",
            items: vec![
                MenuItem::new(b"Copy", 5, Shortcut::ctrl(b'C')),
                MenuItem::new(b"Paste", 6, Shortcut::ctrl(b'V')),
            ],
        },
    ]
}

fn open_menu(theme: &Theme) -> MenuBar {
    let mut m = MenuBar::new(Rect::new(10, 5, 300, 22), test_menus());
    m.layout(theme);
    m.update(&press(30, 15), theme);
    m.update(&release(30, 15), theme);
    m
}

fn scenes(theme: &Theme, menus: bool) -> Vec<(&'static str, Surface)> {
    let mut out = Vec::new();

    let mut g = frame(100, 40);
    Button::new(Rect::new(10, 8, 60, 20), b"OK").draw(&mut g, theme);
    out.push(("widgets/button-draw", g));

    let mut b = Button::new(Rect::new(10, 8, 60, 20), b"OK");
    b.set_enabled(false);
    for i in [hover(30, 15), press(30, 15), release(30, 15)] { b.update(&i); }
    let mut g = frame(100, 40);
    b.draw(&mut g, theme);
    out.push(("widgets/button-disabled", g));

    let mut c = Checkbox::new(Rect::new(10, 10, 120, 20), b"Opt");
    for i in [hover(15, 18), press(15, 18), release(15, 18)] { c.update(&i); }
    let mut g = frame(140, 40);
    c.draw(&mut g, theme);
    out.push(("widgets/checkbox-toggle", g));

    let mut g = frame(80, 40);
    Label::new(Rect::new(10, 8, 35, 16), b"ABCDEFGHIJKLM").draw(&mut g, theme);
    out.push(("widgets/label-clip", g));

    let mut tabs = TabBar::new(Rect::new(10, 8, 70, 24), vec![b"First", b"Second", b"Third", b"Fourth", b"Fifth"], theme);
    for i in 0..5 {
        tabs.scroll_by(if i == 0 { 0 } else { 1 });
        tabs.update(&press(20, 18));
        tabs.update(&release(20, 18));
    }
    tabs.scroll_by(-100);
    tabs.update(&release(20, 18));
    let mut g = frame(100, 50);
    tabs.draw(&mut g, theme);
    out.push(("widgets/tabbar-overflow", g));

    let mut g = frame(20, 200);
    ScrollBar::new(Rect::new(4, 0, 12, 200), 10_000, 100).draw(&mut g, theme);
    out.push(("widgets/scrollbar-thumb", g));

    if menus {
        let m = open_menu(theme);
        let mut g = frame(330, 220);
        m.draw(&mut g, theme);
        out.push(("widgets/menubar-open", g));

        let mut m = open_menu(theme);
        for i in [hover(40, 100), press(40, 100), release(40, 100)] { m.update(&i, theme); }
        let mut g = frame(330, 220);
        m.draw(&mut g, theme);
        out.push(("widgets/menu-disabled", g));
    }

    let mut b = Button::new(Rect::new(20, 20, 100, 24), b"OK");
    b.set_focused(true);
    let mut g = frame(150, 70);
    b.draw(&mut g, theme);
    out.push(("widgets/focus-ring", g));

    // The scale-2 case allocates its 400x160 surface in device pixels.
    let mut g = Surface::sized(400, 160, SCALE);
    g.clear(PAPER);
    Button::new(Rect::new(20, 16, 120, 40), b"OK").draw(&mut g, theme);
    out.push(("widgets/scale-2", g));

    let mut f = TextField::new(Rect::new(10, 10, 60, 20), 100);
    f.set_focused(true);
    f.insert_str("abcdefghijklmnopqrstuvwxyz");
    f.key(&KeyInput::new(Key::Home));
    let mut g = frame(100, 50);
    f.draw(&mut g, theme);
    out.push(("text-entry/scroll-to-cursor", g));

    let mut entries = vec![FileEntry { name: b"Dir".to_vec(), is_dir: true, size: 0 }];
    for i in (0..5).rev() {
        entries.push(FileEntry { name: format!("file{i:03}").into_bytes(), is_dir: false, size: 10 });
    }
    let mut p = FilePicker::new(Rect::new(0, 0, 300, 240), b"/data".to_vec(), entries, theme);
    p.show_error(b"Permission denied");
    let mut g = frame(320, 250);
    p.draw(&mut g, theme);
    out.push(("text-entry/filepicker-errors", g));

    out
}

/// The judged picture as the guest hands it over: BGRX with X set to FF.
fn bgrx(s: &Surface) -> Vec<u8> {
    let mut pixels = Vec::with_capacity(s.width() * s.height() * 4);
    for y in 0..s.height() {
        for x in 0..s.width() {
            let c = s.get_pixel(x, y);
            pixels.extend_from_slice(&[c.b, c.g, c.r, 255]);
        }
    }
    pixels
}

/// The unpaged intent frame for a `w` x `h` picture (suite_intent.rs `layout` and `streams`).
fn intent(picture: &[u8], w: usize, h: usize) -> Vec<u8> {
    let [mw, mh] = MODE;
    let scale = ((mw - 64) / w).min((mh - 64) / h);
    assert!(scale > 0, "picture needs pages");
    let (pw, ph) = (w * scale, h * scale);
    let (px, py) = ((mw - pw) / 2, (mh - ph) / 2);
    let mut out = vec![0u8; mw * mh * 4];
    let put = |out: &mut Vec<u8>, x: usize, y: usize, bgrx: [u8; 4]| out[(y * mw + x) * 4..][..4].copy_from_slice(&bgrx);
    for y in 0..mh {
        for x in 0..mw {
            let v = if (x / 16 + y / 16) % 2 == 1 { 0x7a } else { 0x5a };
            put(&mut out, x, y, [v, v, v, 0xff]);
        }
    }
    let (bx, by, bw, bh) = (px - 2, py - 2, pw + 4, ph + 4);
    for y in by..by + bh {
        for x in bx..bx + bw {
            let edge = x < bx + 2 || x >= bx + bw - 2 || y < by + 2 || y >= by + bh - 2;
            put(&mut out, x, y, if edge { [0xff; 4] } else { [0x1f, 0x13, 0x0c, 0xff] });
        }
    }
    for y in 0..ph {
        for x in 0..pw {
            let src = &picture[((y / scale) * w + x / scale) * 4..][..4];
            put(&mut out, px + x, py + y, [src[0], src[1], src[2], src[3]]);
        }
    }
    out
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (theme, menus) = match args.next().as_deref() {
        Some("current") => (Theme::current(), false), // look-guard:ok: reproduces the digests approved before the fixture swap
        Some("fixture") => (Theme::fixture(), true),
        other => panic!("theme current or fixture, not {other:?}"),
    };
    let out = std::path::PathBuf::from(args.next().expect("output directory"));
    assert!(args.next().is_none(), "unexpected argument");
    std::fs::create_dir_all(&out).expect("create the output directory");
    for (case, surface) in scenes(&theme, menus) {
        let (w, h) = (surface.width(), surface.height());
        let picture = bgrx(&surface);
        let screen = intent(&picture, w, h);
        let name = case.replace('/', "--");
        let png = libimg_encode::encode(&libimg::png::Image { width: MODE[0] as u32, height: MODE[1] as u32, pixels: screen.clone() })
            .expect("encode the intent frame");
        std::fs::write(out.join(format!("{name}.png")), png).expect("write the intent frame");
        println!("{case} judged={w}x{h} judged_sha256={} intent_sha256={}",
            sha256::hex(&sha256::digest(&picture)), sha256::hex(&sha256::digest(&screen)));
    }
}
