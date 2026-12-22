//! Draw the Widget Gallery's pages to PNG at scales 1 and 2:
//! `gallery-render <directory> [page name ...]` writes `<page>-x<scale>.png`, the whole page
//! top to bottom in a window as tall as the page, and `<page>-window-x<scale>.png`, the window
//! at its starting size.
use gallery_render::{app::{Gallery, HEIGHT, WIDTH}, draw, page, png};

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(dir) = args.next() else {
        eprintln!("usage: gallery-render <directory> [page name ...]");
        std::process::exit(2);
    };
    let only: Vec<String> = args.collect();
    std::fs::create_dir_all(&dir).expect("output directory");
    let names = Gallery::new(WIDTH, HEIGHT).page_names();
    for (i, name) in names.iter().enumerate() {
        if !only.is_empty() && !only.iter().any(|o| o.eq_ignore_ascii_case(name)) {
            continue;
        }
        let file = page::key("", name).trim_start_matches('/').to_string();
        for scale in [1, 2] {
            let mut g = Gallery::new(WIDTH, HEIGHT);
            g.open(i);
            let path = format!("{dir}/{file}-window-x{scale}.png");
            std::fs::write(&path, png(&draw(&g, scale))).expect("write PNG");
            println!("{path}");
            // As tall as the page, so the picture holds the page from top to bottom.
            let tall = g.page_height().max(HEIGHT);
            g.resize(WIDTH, tall);
            let path = format!("{dir}/{file}-x{scale}.png");
            std::fs::write(&path, png(&draw(&g, scale))).expect("write PNG");
            println!("{path}");
        }
    }
}
