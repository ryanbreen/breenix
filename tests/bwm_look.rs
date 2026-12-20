//! The window chrome's geometry and focus styling (ruling DEV-536), in its three looks.

#[path = "../userspace/programs/src/bwm/look.rs"]
#[allow(dead_code)] // The colours bwm draws with are not all read here.
mod look;

use look::{Look, Piece, Rect, Rgb};

const FRAME: Rect = [300, 200, 1111, 777];
const LOOKS: [&Look; 3] = [&Look::CURRENT, &Look::FIXTURE, &Look::ALT];

fn atlas_texels(look: &Look, s: i32) -> (Vec<u32>, i32) {
    let [w, h] = look.atlas_size(s);
    let mut texels = vec![0u32; (w * h) as usize];
    for (colour, rects) in look.atlas(s) {
        for [x0, y0, x1, y1] in rects {
            for y in y0..y1 {
                for x in x0..x1 {
                    let texel = &mut texels[(y * w + x) as usize];
                    assert_eq!(*texel, 0, "atlas fills overlap at ({x}, {y})");
                    *texel = colour;
                }
            }
        }
    }
    (texels, w)
}

/// The texel each pixel of `clip` reads, checking that a draw's pieces do not overlap.
fn drawn(groups: &[Vec<Piece>], texels: &[u32], width: i32, clip: Rect) -> Vec<Option<u32>> {
    let (w, h) = (clip[2] - clip[0], clip[3] - clip[1]);
    let mut out = vec![None; (w * h) as usize];
    for piece in groups.iter().flatten() {
        let [x0, y0, x1, y1] = piece.rect;
        for y in y0..y1 {
            for x in x0..x1 {
                assert!(x >= clip[0] && x < clip[2] && y >= clip[1] && y < clip[3]);
                let texel = texels[((piece.source[1] + y - y0) * width + piece.source[0] + x - x0) as usize];
                let slot = &mut out[((y - clip[1]) * w + x - clip[0]) as usize];
                assert!(slot.is_none(), "pieces overlap at ({x}, {y})");
                *slot = Some(texel);
            }
        }
    }
    out
}

#[test]
fn the_drawn_shadow_and_border_are_the_ones_the_frame_check_expects() {
    for (look, s) in LOOKS.into_iter().flat_map(|look| [(look, 1), (look, 2)]) {
        let (texels, width) = atlas_texels(look, s);
        for focused in [false, true] {
            let whole = look.reach(FRAME, s);
            // The whole reach, and a damage rectangle cutting through repeats and a corner.
            for clip in [whole, [FRAME[0] + 7, FRAME[3] - 13 * s, FRAME[2] + 5, whole[3] - 3]] {
                let w = clip[2] - clip[0];
                let shadow = drawn(&look.shadow_pieces(FRAME, focused, s, clip), &texels, width, clip);
                let ring = drawn(&look.ring_pieces(FRAME, focused, s, clip), &texels, width, clip);
                for y in clip[1]..clip[3] {
                    for x in clip[0]..clip[2] {
                        let at = ((y - clip[1]) * w + x - clip[0]) as usize;
                        let alpha = look.shadow_at(FRAME, focused, s, x, y);
                        match shadow[at] {
                            Some(texel) => assert_eq!(texel, (alpha as u32) << 24, "s={s} ({x}, {y})"),
                            // Only pixels the opaque frame covers may go without their shadow.
                            None => assert!(alpha == 0 || look.contains(FRAME, s, x, y), "s={s} ({x}, {y}) lost its shadow"),
                        }
                        let border = look.ring_at(FRAME, focused, s, x, y)
                            .map(|([r, g, b], a)| (a as u32) << 24 | (r as u32) << 16 | (g as u32) << 8 | b as u32);
                        assert_eq!(ring[at], border, "s={s} ({x}, {y})");
                    }
                }
            }
        }
    }
}

#[test]
fn the_outline_rounds_all_four_corners_alike() {
    for (look, s) in LOOKS.into_iter().flat_map(|look| [(look, 1), (look, 2)]) {
        let runs = look.outline(FRAME, s);
        for y in FRAME[1]..FRAME[3] {
            let mirror = FRAME[1] + FRAME[3] - 1 - y;
            assert_eq!(look.row(FRAME, s, y), look.row(FRAME, s, mirror));
            let covering: Vec<_> = runs.iter().filter(|r| y >= r[1] && y < r[3]).map(|r| (r[0], r[2])).collect();
            assert_eq!(covering, [look.row(FRAME, s, y).unwrap()]);
        }
        let (x0, x1) = look.row(FRAME, s, FRAME[1]).unwrap();
        assert!(x0 - FRAME[0] >= look.radius * s / 3 && x0 - FRAME[0] == FRAME[2] - x1, "the corner is not round: {x0}");
        assert!(!look.contains(FRAME, s, FRAME[0], FRAME[1]));
        assert_eq!(look.row(FRAME, s, FRAME[1] + look.radius * s), Some((FRAME[0], FRAME[2])));
    }
    // A frame without room for its corners stays a rectangle, with no shadow.
    for look in LOOKS {
        let small = [0, 0, 60, 2 * look.radius - 1];
        assert_eq!(look.outline(small, 1), [small]);
        assert!(look.shadow_pieces(small, true, 1, [-99, -99, 99, 99]).is_empty());
    }
}

#[test]
fn focus_reads_as_light_and_depth_and_not_as_a_saturated_fill() {
    // The product's look: the fixture is saturated on purpose, and the alternate is light.
    let look = &Look::CURRENT;
    let light = |c: Rgb| c.iter().map(|&v| v as i32).sum::<i32>();
    let spread = |c: Rgb| c.iter().max().unwrap() - c.iter().min().unwrap();
    let (on, off) = (look.style(true), look.style(false));
    assert!(light(on.title_text) > light(off.title_text) + 150);
    assert!(light(on.title_top) > light(off.title_top) && light(on.title_bottom) > light(off.title_bottom));
    for style in [on, off] {
        assert!(light(style.title_top) > light(style.title_bottom), "no gradient");
        assert_eq!(style.title_row(500, 34), style.title_bottom, "the body leaves the title bar's tone");
        for tone in [style.title_top, style.title_bottom, style.border] {
            assert!(spread(tone) <= 32, "{tone:?} is a saturated fill");
        }
    }
    // Everywhere the unfocused shadow falls, the focused one is at least as dark.
    for s in [1, 2] {
        for x in FRAME[0] - 40 * s..FRAME[0] {
            let (strong, weak) = (look.shadow_at(FRAME, true, s, x, 500), look.shadow_at(FRAME, false, s, x, 500));
            assert!(strong >= weak && (weak == 0 || strong > weak), "s={s} x={x}: {strong} and {weak}");
        }
    }
}
