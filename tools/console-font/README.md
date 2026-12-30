# The console font

This program draws the font of `libs/console-font`, which the kernel's console, its panic
screen, the boot manager, and the 16 and 32 pixel text of libgfx use. Its shapes are
Breenix's own. Each character is a few strokes, curves, and dots in `src/ascii.rs`,
`src/latin.rs`, or `src/signs.rs`, and nothing is traced, converted, or copied from another font.

- `src/face.rs` has the measures of each size and weight: the cell, the height of the
  capitals and of the small letters, how far round letters go past them, and the
  thickness of a stem and a bar. These are whole pixels, so stems and bars are sharp.
- `src/pen.rs` turns strokes into the coverage of each pixel.

To change a shape, edit it, then write the tables again and run the test that compares
them with what is drawn:

```sh
cargo run --release --manifest-path tools/console-font/Cargo.toml
cargo test --release --manifest-path tools/console-font/Cargo.toml
```

`libs/console-font/src/tables` has a file for each size and weight of each of the three
sets of characters. It is a byte for each pixel, 0 for the background and 255 for ink: the rows
of the first cell from the top, then those of the second, and so on.
