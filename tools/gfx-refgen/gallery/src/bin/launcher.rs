//! Draw the launcher over the shipped catalog to PNG at scales 1 and 2:
//! `cargo run --bin launcher -- <directory>` writes it as it opens, with a row under the
//! pointer, with the last program selected, with searches that find a few programs, one long
//! name, and no program, with part of the search selected, and with a program that did not
//! start over a bad catalog line. `-- <directory> <size>` draws it at another font size.
use gallery_render::launcher::{catalog, layout, view::View};
use gallery_render::surface::Surface;
use gallery_render::ttf_font::{CachedFont, Font};
use gallery_render::{png, text, InputState, Key, KeyInput, Theme};

/// The display's logical height, and the display font's default size.
const SCREEN_H: i32 = 800;
const FONT_SIZE: f32 = 14.0;

fn main() {
    let Some(dir) = std::env::args().nth(1) else {
        eprintln!("usage: launcher <directory> [<font size>]");
        std::process::exit(2);
    };
    let size = std::env::args().nth(2).map_or(FONT_SIZE, |s| s.parse().expect("font size"));
    std::fs::create_dir_all(&dir).expect("output directory");
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
    let read = |path: &str| std::fs::read(format!("{root}/{path}")).unwrap_or_else(|e| panic!("{path}: {e}"));
    let shipped = String::from_utf8(read("userspace/programs/share/applications/catalog")).expect("catalog text")
        + "A program whose name is much longer than the launcher's row has room to show it on one line\tAnd whose description runs on past the end of the row in just the same way as its name does\tgui\t/bin/x\n";
    text::set_font(Some(CachedFont::with_default_cache(Font::parse(&read("fonts/DejaVuSans.ttf")).expect("DejaVu Sans"))), size);
    for scale in [1u32, 2] {
        for name in ["open", "hover", "last", "query", "selected", "one", "none", "failed"] {
            let bad = if name == "failed" { "short\trow\n" } else { "" };
            let (entries, errors) = catalog::parse(&format!("{shipped}{bad}"));
            let (w, h) = layout::window(SCREEN_H, errors.len());
            let mut view = View::new((entries, errors));
            view.layout((w, h));
            let query = match name {
                "query" | "selected" => "demo",
                "one" => "much longer",
                "none" => "no such program",
                _ => "",
            };
            view.key(&KeyInput::text(query));
            match name {
                "hover" => {
                    let r = view.list.rect_of(4);
                    view.pointer(&InputState::from_raw(r.x + 60, r.y + r.h / 2, 0, 0, 0));
                }
                "last" => {
                    for _ in 0..view.list.items().len() {
                        view.key(&KeyInput::new(Key::Down));
                    }
                }
                "selected" => {
                    view.search.select(1, 3);
                }
                "failed" => view.failed("Missing program: /usr/bin/no-such-app".into()),
                _ => {}
            }
            let mut fb = Surface::logical(w, h, scale);
            view.draw(&mut fb, Theme::active());
            let path = format!("{dir}/launcher-{name}-x{scale}.png");
            std::fs::write(&path, png(&fb)).expect("write PNG");
            println!("{path}");
        }
    }
}
