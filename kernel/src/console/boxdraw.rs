//! Breenix's geometric glyphs: lines (U+2500 to U+257F), whose arms are absent,
//! light, heavy or double, blocks and shades (U+2580 to U+259F), and Braille
//! (U+2800 to U+28FF). Coordinates are derived from the current cell dimensions.
//! This table is the glyph geometry, shared with the pixel read-back oracle.

#[derive(Clone, Copy)]
struct Arms {
    up: u8,
    right: u8,
    down: u8,
    left: u8,
}

const fn arms(up: u8, right: u8, down: u8, left: u8) -> Arms {
    Arms {
        up,
        right,
        down,
        left,
    }
}

const SHAPES: [Arms; 128] = [
    arms(0, 1, 0, 1),
    arms(0, 2, 0, 2),
    arms(1, 0, 1, 0),
    arms(2, 0, 2, 0),
    arms(0, 1, 0, 1),
    arms(0, 2, 0, 2),
    arms(1, 0, 1, 0),
    arms(2, 0, 2, 0),
    arms(0, 1, 0, 1),
    arms(0, 2, 0, 2),
    arms(1, 0, 1, 0),
    arms(2, 0, 2, 0),
    arms(0, 1, 1, 0),
    arms(0, 2, 1, 0),
    arms(0, 1, 2, 0),
    arms(0, 2, 2, 0),
    arms(0, 0, 1, 1),
    arms(0, 0, 1, 2),
    arms(0, 0, 2, 1),
    arms(0, 0, 2, 2),
    arms(1, 1, 0, 0),
    arms(1, 2, 0, 0),
    arms(2, 1, 0, 0),
    arms(2, 2, 0, 0),
    arms(1, 0, 0, 1),
    arms(1, 0, 0, 2),
    arms(2, 0, 0, 1),
    arms(2, 0, 0, 2),
    arms(1, 1, 1, 0),
    arms(1, 2, 1, 0),
    arms(2, 1, 1, 0),
    arms(1, 1, 2, 0),
    arms(2, 1, 2, 0),
    arms(2, 2, 1, 0),
    arms(1, 2, 2, 0),
    arms(2, 2, 2, 0),
    arms(1, 0, 1, 1),
    arms(1, 0, 1, 2),
    arms(2, 0, 1, 1),
    arms(1, 0, 2, 1),
    arms(2, 0, 2, 1),
    arms(2, 0, 1, 2),
    arms(1, 0, 2, 2),
    arms(2, 0, 2, 2),
    arms(0, 1, 1, 1),
    arms(0, 1, 1, 2),
    arms(0, 2, 1, 1),
    arms(0, 2, 1, 2),
    arms(0, 1, 2, 1),
    arms(0, 1, 2, 2),
    arms(0, 2, 2, 1),
    arms(0, 2, 2, 2),
    arms(1, 1, 0, 1),
    arms(1, 1, 0, 2),
    arms(1, 2, 0, 1),
    arms(1, 2, 0, 2),
    arms(2, 1, 0, 1),
    arms(2, 1, 0, 2),
    arms(2, 2, 0, 1),
    arms(2, 2, 0, 2),
    arms(1, 1, 1, 1),
    arms(1, 1, 1, 2),
    arms(1, 2, 1, 1),
    arms(1, 2, 1, 2),
    arms(2, 1, 1, 1),
    arms(1, 1, 2, 1),
    arms(2, 1, 2, 1),
    arms(2, 1, 1, 2),
    arms(2, 2, 1, 1),
    arms(1, 1, 2, 2),
    arms(1, 2, 2, 1),
    arms(2, 2, 1, 2),
    arms(1, 2, 2, 2),
    arms(2, 1, 2, 2),
    arms(2, 2, 2, 1),
    arms(2, 2, 2, 2),
    arms(0, 1, 0, 1),
    arms(0, 2, 0, 2),
    arms(1, 0, 1, 0),
    arms(2, 0, 2, 0),
    arms(0, 3, 0, 3),
    arms(3, 0, 3, 0),
    arms(0, 3, 1, 0),
    arms(0, 1, 3, 0),
    arms(0, 3, 3, 0),
    arms(0, 0, 1, 3),
    arms(0, 0, 3, 1),
    arms(0, 0, 3, 3),
    arms(1, 3, 0, 0),
    arms(3, 1, 0, 0),
    arms(3, 3, 0, 0),
    arms(1, 0, 0, 3),
    arms(3, 0, 0, 1),
    arms(3, 0, 0, 3),
    arms(1, 3, 1, 0),
    arms(3, 1, 3, 0),
    arms(3, 3, 3, 0),
    arms(1, 0, 1, 3),
    arms(3, 0, 3, 1),
    arms(3, 0, 3, 3),
    arms(0, 3, 1, 3),
    arms(0, 1, 3, 1),
    arms(0, 3, 3, 3),
    arms(1, 3, 0, 3),
    arms(3, 1, 0, 1),
    arms(3, 3, 0, 3),
    arms(1, 3, 1, 3),
    arms(3, 1, 3, 1),
    arms(3, 3, 3, 3),
    arms(0, 1, 1, 0),
    arms(0, 0, 1, 1),
    arms(1, 0, 0, 1),
    arms(1, 1, 0, 0),
    arms(0, 0, 0, 0),
    arms(0, 0, 0, 0),
    arms(0, 0, 0, 0),
    arms(0, 0, 0, 1),
    arms(1, 0, 0, 0),
    arms(0, 1, 0, 0),
    arms(0, 0, 1, 0),
    arms(0, 0, 0, 2),
    arms(2, 0, 0, 0),
    arms(0, 2, 0, 0),
    arms(0, 0, 2, 0),
    arms(0, 2, 0, 1),
    arms(1, 0, 2, 0),
    arms(0, 1, 0, 2),
    arms(2, 0, 1, 0),
];

fn band(position: i32, centre: i32, thickness: i32) -> bool {
    position >= centre - (thickness - 1) / 2 && position <= centre + thickness / 2
}

/// Whether this module draws a glyph.
pub const fn draws(glyph: u16) -> bool {
    matches!(glyph, 0x2500..=0x259f | 0x2800..=0x28ff)
}

/// The Block Elements: eighths, halves, quadrants, and shades. A part and the part that fills the rest of the
/// cell share no pixel, and a shade is flat, so cells side by side show no seam.
fn block(index: usize, width: usize, height: usize, x: usize, y: usize) -> u8 {
    // The pixels of `n` eighths of a length.
    let eighths = |length: usize, n: usize| (length * n + 4) / 8;
    let left = x < eighths(width, 4);
    let top = y < height - eighths(height, 4);
    let quadrants = |upper_left: bool, upper_right: bool, lower_left: bool, lower_right: bool| match (top, left) {
        (true, true) => upper_left,
        (true, false) => upper_right,
        (false, true) => lower_left,
        (false, false) => lower_right,
    };
    let ink = match index {
        0x00 => top,
        0x01..=0x08 => y >= height - eighths(height, index),
        0x09..=0x0f => x < eighths(width, 0x10 - index),
        0x10 => !left,
        0x11..=0x13 => return ((index - 0x10) * 64) as u8,
        0x14 => y < eighths(height, 1),
        0x15 => x >= width - eighths(width, 1),
        0x16 => quadrants(false, false, true, false),
        0x17 => quadrants(false, false, false, true),
        0x18 => quadrants(true, false, false, false),
        0x19 => quadrants(true, false, true, true),
        0x1a => quadrants(true, false, false, true),
        0x1b => quadrants(true, true, true, false),
        0x1c => quadrants(true, true, false, true),
        0x1d => quadrants(false, true, false, false),
        0x1e => quadrants(false, true, true, false),
        _ => quadrants(false, true, true, true),
    };
    if ink { 255 } else { 0 }
}

/// Braille: two columns of four dots, at one distance from each other across cells. The low byte says which are
/// there: the first three of the left column, the first three of the right one, and then the fourth of each.
fn braille(dots: u8, width: usize, height: usize, x: usize, y: usize) -> u8 {
    let size = (width + 2) / 4;
    // The dot whose square has the pixel at `at`, of `count` in `length`.
    let dot = |at: usize, length: usize, count: usize| {
        let margin = (length / count).saturating_sub(size).div_ceil(2);
        (0..count).find(|n| (n * length / count + margin..n * length / count + margin + size).contains(&at))
    };
    let (Some(column), Some(row)) = (dot(x, width, 2), dot(y, height, 4)) else { return 0 };
    let bit = if row == 3 { 6 + column } else { column * 3 + row };
    if dots >> bit & 1 != 0 { 255 } else { 0 }
}

/// Integer coverage, including the cursor band so adjacent text rows join.
pub fn coverage(glyph: u16, width: usize, height: usize, x: usize, y: usize) -> u8 {
    if !draws(glyph) || x >= width || y >= height {
        return 0;
    }
    match glyph {
        0x2580..=0x259f => return block(usize::from(glyph - 0x2580), width, height, x, y),
        0x2800..=0x28ff => return braille(glyph as u8, width, height, x, y),
        _ => {}
    }
    let index = usize::from(glyph - 0x2500);
    let (x, y, w, h) = (x as i32, y as i32, width as i32, height as i32);
    let (cx, cy) = (w / 2, h / 2);
    let light = (h / 16).max(1);
    let shape = SHAPES[index];
    if (0x71..=0x73).contains(&index) {
        let diagonal = |rising: bool| {
            let yy = if rising { h - 1 - y } else { y };
            (x * (h - 1) - yy * (w - 1)).abs() <= light * (h - 1) / 2
        };
        return if (index != 0x72 && diagonal(true)) || (index != 0x71 && diagonal(false)) {
            255
        } else {
            0
        };
    }
    // Rounded corners replace the central right angle by a quarter annulus.
    if (0x6d..=0x70).contains(&index) {
        let radius = (w / 3).max(2);
        let sx = if shape.right != 0 { 1 } else { -1 };
        let sy = if shape.down != 0 { 1 } else { -1 };
        let dx = (x - cx) * sx;
        let dy = (y - cy) * sy;
        let ink = if dx >= radius {
            band(y, cy, light)
        } else if dy >= radius {
            band(x, cx, light)
        } else if dx >= 0 && dy >= 0 {
            let distance = (dx - radius) * (dx - radius) + (dy - radius) * (dy - radius);
            let outer = radius + light / 2;
            let inner = radius - (light + 1) / 2;
            distance <= outer * outer && distance >= inner * inner
        } else {
            false
        };
        return if ink { 255 } else { 0 };
    }
    let dashed = match index {
        4..=7 => 3,
        8..=11 => 4,
        0x4c..=0x4f => 2,
        _ => 0,
    };
    let horizontal = shape.right != 0 || shape.left != 0;
    if dashed != 0 {
        let (position, length) = if horizontal { (x, w) } else { (y, h) };
        // Each dash has a one-light-stroke gap, including the cell seam.
        if (position * dashed) % length >= length - (light * dashed).min(length / 2) {
            return 0;
        }
    }
    let stroke = |weight: u8, position: i32, centre: i32| match weight {
        1 => band(position, centre, light),
        2 => band(position, centre, 2 * light),
        3 => band(position, centre - light - 1, light) || band(position, centre + light + 1, light),
        _ => false,
    };
    let offset = light + 1;
    // Corners join corresponding lanes. A branch off a continuing double
    // stroke stops at the near lane, rather than bridging its central gap.
    let right_start = if shape.right == 3 && shape.up == 3 && shape.down == 0 {
        cx - (y - cy).signum() * offset
    } else if shape.right == 3 && shape.down == 3 && shape.up == 0 {
        cx + (y - cy).signum() * offset
    } else if shape.up == 3 && shape.down == 3 {
        if shape.left == 0 || shape.right == 3 {
            cx + offset
        } else {
            cx
        }
    } else if shape.up == 3 || shape.down == 3 {
        cx - offset
    } else {
        cx
    };
    let left_end = if shape.left == 3 && shape.up == 3 && shape.down == 0 {
        cx + (y - cy).signum() * offset
    } else if shape.left == 3 && shape.down == 3 && shape.up == 0 {
        cx - (y - cy).signum() * offset
    } else if shape.up == 3 && shape.down == 3 {
        if shape.right == 0 || shape.left == 3 {
            cx - offset
        } else {
            cx
        }
    } else if shape.up == 3 || shape.down == 3 {
        cx + offset
    } else {
        cx
    };
    let down_start = if shape.down == 3 && shape.right == 3 && shape.left == 0 {
        cy + (x - cx).signum() * offset
    } else if shape.down == 3 && shape.left == 3 && shape.right == 0 {
        cy - (x - cx).signum() * offset
    } else if shape.right == 3 && shape.left == 3 {
        if shape.up == 0 || shape.down == 3 {
            cy + offset
        } else {
            cy
        }
    } else if shape.right == 3 || shape.left == 3 {
        cy - offset
    } else {
        cy
    };
    let up_end = if shape.up == 3 && shape.right == 3 && shape.left == 0 {
        cy - (x - cx).signum() * offset
    } else if shape.up == 3 && shape.left == 3 && shape.right == 0 {
        cy + (x - cx).signum() * offset
    } else if shape.right == 3 && shape.left == 3 {
        if shape.down == 0 || shape.up == 3 {
            cy - offset
        } else {
            cy
        }
    } else if shape.right == 3 || shape.left == 3 {
        cy + offset
    } else {
        cy
    };
    let ink = (x >= right_start - (light - 1) / 2 && stroke(shape.right, y, cy))
        || (x <= left_end + light / 2 && stroke(shape.left, y, cy))
        || (y >= down_start - (light - 1) / 2 && stroke(shape.down, x, cx))
        || (y <= up_end + light / 2 && stroke(shape.up, x, cx));
    if ink {
        255
    } else {
        0
    }
}
