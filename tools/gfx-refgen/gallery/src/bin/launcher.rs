//! Draw the launcher over the shipped catalog to PNG at scales 1 and 2:
//! `cargo run --bin launcher -- <directory>` writes it as it opens, with a row under the
//! pointer, with the last program selected, and with queries that find a few programs, one
//! long name, and an empty list.
use gallery_render::launcher::{catalog, layout::Layout, view};
use gallery_render::surface::Surface;
use gallery_render::ttf_font::{CachedFont, Font};
use gallery_render::{png, InputState, Key, KeyInput};

/// The window's logical width, the most rows it shows, and the display font's default size.
const WIDTH: i32 = 532;
const ROWS: usize = 12;
const FONT_SIZE: f32 = 14.0;

fn main() {
    let Some(dir) = std::env::args().nth(1) else {
        eprintln!("usage: launcher <directory>");
        std::process::exit(2);
    };
    std::fs::create_dir_all(&dir).expect("output directory");
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
    let read = |path: &str| std::fs::read(format!("{root}/{path}")).unwrap_or_else(|e| panic!("{path}: {e}"));
    let shipped = String::from_utf8(read("userspace/programs/share/applications/catalog")).expect("catalog text");
    let (mut entries, errors) = catalog::parse(&shipped);
    entries.extend(catalog::parse("A program whose name is much longer than the launcher's row has room to show it\tAnd whose description runs on past the end of the row in just the same way as its name does\tgui\t/bin/x\n").0);
    let sans = read("fonts/DejaVuSans.ttf");
    let mut font = Some(CachedFont::with_default_cache(Font::parse(&sans).expect("DejaVu Sans")));
    for scale in [1u32, 2] {
        let full = Layout::new(font.as_ref(), FONT_SIZE, scale, WIDTH * scale as i32, 0).panel(ROWS);
        let (w, h) = (WIDTH, full.h / scale as i32 + 20);
        for name in ["open", "hover", "last", "query", "one", "none"] {
            let mut state = view::State::new(&entries);
            let query: &[u8] = match name {
                "query" => b"demo",
                "one" => b"much longer",
                "none" => b"no such program",
                _ => b"",
            };
            state.query[..query.len()].copy_from_slice(query);
            state.query_len = query.len();
            state.search(&entries);
            let layout = Layout::new(font.as_ref(), FONT_SIZE, scale, w * scale as i32, h * scale as i32).panel(state.list.items().len());
            state.place(&layout);
            match name {
                "hover" => {
                    let r = state.list.rect_of(4);
                    state.list.update(&InputState::from_raw(r.x + 60, r.y + r.h / 2, 0, 0, 0));
                }
                "last" => {
                    for _ in 0..entries.len() {
                        state.list.key(&KeyInput::new(Key::Down));
                    }
                }
                _ => {}
            }
            let mut fb = Surface::logical(w, h, scale);
            let (dw, dh) = (fb.width(), fb.height());
            view::render(&mut fb, dw, dh, &state, &mut font, FONT_SIZE, &entries, &errors);
            let path = format!("{dir}/launcher-{name}-x{scale}.png");
            std::fs::write(&path, png(&fb)).expect("write PNG");
            println!("{path}");
        }
    }
}
