//! `PAINT` and `CLIP` on this system's device (`docs/gui/gpu-abi.md`): gradients, pictures, clips, groups, blends, blurs,
//! shadows, glyphs, and paths.
//!
//! The pictures are BreenGL's own cases: `paints.rs` here is a link into its repository, and each pixel that it expects is
//! computed from a definition. The streams are those of BreenGL's `crates/system/tests/streams.rs`, as a stranger might send
//! them. What a device without `PAINT` draws in their place is no part of this suite, and there its cases fail.

#[path = "../../../../breengel/crates/system/tests/costs.rs"]
#[allow(dead_code, unexpected_cfgs)]
mod costs;
mod device;
mod paints;
#[path = "../../../../breengel/crates/system/tests/streams.rs"]
#[allow(dead_code, unexpected_cfgs)]
mod streams;

use breenix_suite::suite::{case, category, suite, Case, CaseError, CaseResult, Suite};

static SUITE: Suite = suite("paints", "Gradients, groups, blurs, and clips", &[
    category("pictures", "what libgfx paints, beside its definition", paints::PAINT),
    category("device", "what the kernel takes, draws, and gives back", &[
        case("strangers", "Random streams, two of three with damage, are refused as the check says or draw what the reference draws", device::strangers),
        case("killed", "A program that is killed amid groups and blurs leaves no layer, no context, and no harm behind", device::killed),
        case("nothing-old", "A new layer has nothing of the picture that another program drew before", device::nothing_old),
        case("limit", "The costliest streams that the limits let through end long before the device counts as hung", device::limit),
    ]),
]);

fn main() {
    SUITE.run()
}

// What BreenGL's cases take from their own harness.

use libgfx_ref::color::Color;

const INK: Color = Color::rgb(200, 30, 90);
const WHITE: Color = Color::rgb(255, 255, 255);

/// A file of BreenGL's repository, where the system has it.
macro_rules! repository {
    ("fonts/DejaVuSans.ttf") => {
        "/usr/share/fonts/DejaVuSans.ttf"
    };
}
pub(crate) use repository;

#[allow(non_snake_case)]
fn CaseError(message: String) -> CaseError {
    CaseError::Fail(message)
}
fn ensure(condition: bool, section: &str, message: impl AsRef<str>) -> CaseResult {
    if condition { Ok(()) } else { Err(CaseError(format!("{} (docs/breengel.md section {section} of BreenGL)", message.as_ref()))) }
}
fn outcome(answer: i64) -> String {
    format!("failed with error {}", -answer)
}
fn in_rect(x: i64, y: i64, rx: i64, ry: i64, rw: i64, rh: i64) -> bool {
    rw > 0 && rh > 0 && x >= rx && x < rx + rw && y >= ry && y < ry + rh
}
/// The last picture that a case judged is shown.
fn remember_frame(pixels: &[u8], width: usize, height: usize, _: Option<Vec<u8>>) {
    if width * height <= 1 << 21 {
        let _ = breenix_suite::suite::judged_readback(&pixels[..width * height * 4], width as u32, height as u32);
    }
}

/// A seeded xorshift generator, so that a random scene is the same in every run.
struct Seeded(u64);
impl Seeded {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn range(&mut self, lo: i32, hi: i32) -> i32 {
        lo + (self.next() % (hi - lo + 1) as u64) as i32
    }
}
