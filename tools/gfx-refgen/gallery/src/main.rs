//! Draw the Widget Gallery's pages to PNG at scales 1 and 2:
//! `gallery-render <directory> [--size WxH] [--font FILE] [--font-size N] [page name ...]` writes `<page>-x<scale>.png`, the
//! whole page top to bottom in a window as tall as the page; `<page>-window-x<scale>.png`, the
//! window at its starting size (or `--size`); and `<page>-window-end-x<scale>.png`, that window
//! scrolled to the page's end, where the Try it card is. `--font` and `--font-size` draw as
//! breengel does with that display font and size configured.
use gallery_render::{app::{Gallery, HEIGHT, WIDTH}, draw, page, png, text, ttf_font::{CachedFont, Font}};

fn usage() -> ! {
    eprintln!("usage: gallery-render <directory> [--size WxH] [--font FILE] [--font-size N] [page name ...]");
    std::process::exit(2);
}

fn main() {
    let mut args = std::env::args().skip(1).peekable();
    let Some(dir) = args.next() else { usage() };
    let (mut w, mut h) = (WIDTH, HEIGHT);
    if args.peek().map(String::as_str) == Some("--size") {
        args.next();
        let size = args.next().unwrap_or_else(|| usage());
        let parsed = size.split_once('x').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)));
        let Some((sw, sh)) = parsed.filter(|&(sw, sh): &(i32, i32)| sw > 0 && sh > 0) else { usage() };
        (w, h) = (sw, sh);
    }
    let mut font = None;
    if args.peek().map(String::as_str) == Some("--font") {
        args.next();
        let bytes = std::fs::read(args.next().unwrap_or_else(|| usage())).expect("font file");
        font = Some(CachedFont::with_default_cache(Font::parse(&bytes).expect("font")));
    }
    let mut size = 14.0;
    if args.peek().map(String::as_str) == Some("--font-size") {
        args.next();
        size = args.next().and_then(|n| n.parse().ok()).unwrap_or_else(|| usage());
    }
    text::set_font(font, size);
    let only: Vec<String> = args.collect();
    std::fs::create_dir_all(&dir).expect("output directory");
    let names = Gallery::new(w, h).page_names();
    let write = |path: String, g: &Gallery, scale: u32| {
        std::fs::write(&path, png(&draw(g, scale))).expect("write PNG");
        println!("{path}");
    };
    for (i, name) in names.iter().enumerate() {
        if !only.is_empty() && !only.iter().any(|o| o.eq_ignore_ascii_case(name)) {
            continue;
        }
        let file = page::key("", name).trim_start_matches('/').to_string();
        for scale in [1, 2] {
            let mut g = Gallery::new(w, h);
            g.open(i);
            write(format!("{dir}/{file}-window-x{scale}.png"), &g, scale);
            // The wheel over the page, down to its end.
            let c = g.content();
            g.pointer(&gallery_render::InputState::from_raw(c.x + c.w / 2, h / 2, 0, 0, 0));
            g.wheel(-1000);
            write(format!("{dir}/{file}-window-end-x{scale}.png"), &g, scale);
            // As tall as the page, so the picture holds the page from top to bottom.
            let mut g = Gallery::new(w, h);
            g.open(i);
            let tall = g.page_height().max(h);
            g.resize(w, tall);
            write(format!("{dir}/{file}-x{scale}.png"), &g, scale);
        }
    }
}
