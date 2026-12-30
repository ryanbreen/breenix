//! Draws the console font.
//!
//! Every character is a few strokes and curves, which `ascii`, `latin`, and `signs` place by the
//! measures in `face`. `pen` turns them into coverage. `cargo run --release` writes the
//! tables that `libs/console-font` holds, and the test says that they are what it draws.
//! After a change to a shape, look at the letters at their true size too: see README.md.

mod ascii;
mod face;
mod latin;
#[path = "../../../libs/console-font/src/marks.rs"]
mod marks;
mod pen;
mod signs;

use std::path::Path;

/// The characters of each table, in its order.
fn parts() -> [(&'static str, Vec<char>); 3] {
    [
        ("ascii", (' '..='~').chain(['\u{fffd}']).collect()),
        ("latin", ('\u{a1}'..='\u{17f}').filter(|c| *c != '\u{ad}').collect()),
        ("marks", marks::MARKS.to_vec()),
    ]
}

/// Every table's file name and bytes.
fn tables() -> Vec<(String, Vec<u8>)> {
    let table = |face: face::Face, characters: &[char]| {
        characters
            .iter()
            .flat_map(|&c| {
                let mut hand = ascii::Hand::new(face);
                if marks::MARKS.contains(&c) { hand.sign(c) } else { hand.draw(c) }
                hand.d.coverage(face.width, face.height, face.baseline)
            })
            .collect()
    };
    let mut all = Vec::new();
    for face in face::FACES {
        let weight = if face.bold { "bold" } else { "regular" };
        for (part, characters) in parts() {
            all.push((format!("{part}-{}-{weight}.bin", face.height), table(face, &characters)));
        }
    }
    all
}

fn main() -> std::io::Result<()> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../libs/console-font/src/tables");
    let folder = std::env::args_os().nth(1).map_or(folder, Into::into);
    std::fs::create_dir_all(&folder)?;
    for (name, bytes) in tables() {
        std::fs::write(folder.join(name), bytes)?;
    }
    Ok(())
}

#[test]
fn the_library_holds_what_is_drawn() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../libs/console-font/src/tables");
    for (name, bytes) in tables() {
        let held = std::fs::read(folder.join(&name)).unwrap();
        assert!(held == bytes, "{name} is not what the generator draws; run it again");
    }
}
