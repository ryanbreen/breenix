//! setfont(8), fbset(1), fb.modes(5), and console contract §§1.5 and 3.
//! The privileged supervisor retains the original state outside the child's
//! process group. No key events are sent to an existing login terminal.
use crate::console::check;
use bu_case::{Case, Goldens};
use bu_vt::{self as vt, font::Font};
use libbreenix::{
    gpu::{self, abi::Modes},
    input::{key, kind, Capability, Injector},
};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io,
    os::unix::ffi::OsStrExt,
    path::Path,
};

fn modes() -> io::Result<Modes> {
    // Like suite_console::prepare, request native startup before MODES.
    // The live console may still be on its boot framebuffer.
    let (rc, caps) = gpu::caps();
    if rc != 0 || caps.status != gpu::abi::status::ADMITTED {
        return Err(io::Error::other(format!(
            "GPU admission failed (result {rc}, status {})",
            caps.status
        )));
    }
    let (rc, m) = gpu::modes();
    if rc != 0 {
        return Err(io::Error::other(format!("MODES returned {rc}")));
    }
    check(
        rc == 0 && m.owner_depth == 0 && m.current_mode().is_some(),
        "need text console ownership",
    )?;
    Ok(m)
}

fn display_line() -> io::Result<String> {
    let screen = fs::read_to_string("/proc/console/check")?;
    check(
        screen
            .lines()
            .any(|s| s == "console check: shadow and screen identical"),
        "screen differs from shadow",
    )?;
    screen
        .lines()
        .find_map(|s| s.strip_prefix("console display: "))
        .map(str::to_owned)
        .ok_or_else(|| io::Error::other("missing display dimensions"))
}

// The generated PSF2s have a 32-byte header followed by 256 packed
// glyphs and a direct mapping of printable Latin-1 (fonts/generate.py).
const SMALL: &[u8] = include_bytes!("../../../../userland/setfont/fonts/breen-8x12.psf");
const LARGE: &[u8] = include_bytes!("../../../../userland/setfont/fonts/breen-8x16.psf");
fn bitmap(psf: &[u8], height: usize) -> Font {
    let rows = psf[32..]
        .chunks_exact(height)
        .take(256)
        .map(|glyph| {
            let mut slot = [0; 32];
            slot[..height].copy_from_slice(glyph);
            slot
        })
        .collect();
    let map = (32..127).chain(160..256).map(|u| [u, u]).collect();
    Font {
        rows,
        height: height as u16,
        map,
    }
}

pub struct Display<'a> {
    id: &'a str,
    scratch: &'a Path,
    tty: File,
    original: Font,
    layout: String,
    mode: u32,
    expected: u32,
}

impl<'a> Display<'a> {
    pub fn prepare(
        case: &'a Case,
        program: &Path,
        active: u8,
        scratch: &'a Path,
        args: &mut [OsString],
        golden: &mut Goldens,
    ) -> io::Result<Self> {
        let list = modes()?;
        let current = list.current_mode().unwrap();
        let mut expected = list.current;
        let id = case.id.as_str();
        let n = match id {
            "raw" => 2,
            "save-load" => 1,
            _ => active,
        };
        let tty = vt::open(format!("/dev/tty{n}"), false)?;
        let original = Font::read(&tty)?;
        let layout = display_line()?;
        if program.file_name().is_some_and(|p| p == "setfont") {
            // A different VT can own the shared cell size. Do not start
            // if restoring this VT's face would select a different grid.
            let bitmap = layout.contains(" (8x");
            check(
                if original.height == 0 {
                    !bitmap
                } else {
                    layout.contains(&format!(", font {} (8x", original.height))
                },
                "target font does not own the current cell size",
            )?;
        }
        let (w, h) = (current.width, current.height);
        let mut out = String::new();
        match (program.file_name().and_then(OsStr::to_str), id) {
            (Some("setfont"), "raw") => {
                fs::write(
                    scratch.join(OsStr::from_bytes(b"r\xff")),
                    &LARGE[32..32 + 256 * 16],
                )?;
                fs::write(scratch.join("map"), b"65 U+2603\n")?;
            }
            (Some("setfont"), "map-only") => fs::write(scratch.join("map"), b"65 U+2603\n")?,
            (Some("setfont"), "bad-map") => fs::write(scratch.join("bad"), b"256 U+0041\n")?,
            (
                Some("setfont"),
                "default" | "reset" | "save-load" | "save-only" | "double" | "byte-map",
            ) => {}
            (Some("fbset"), "timing" | "unknown") => {}
            (Some("fbset"), "show" | "info") => {
                // GPU scanout formats have four bytes per pixel (gpu-abi).
                out = format!("mode \"{w}x{h}\"\n    geometry {w} {h} {w} {h} 32\nendmode\n");
                if id == "info" {
                    let names = list
                        .mode_list()
                        .map(|(_, m)| format!("{}x{}", m.width, m.height))
                        .collect::<Vec<_>>()
                        .join(" ");
                    out.push_str(&format!(
                        "Frame buffer: Breenix GPU\nMaximum: {}x{}\nScale: {}\nModes: {names}\n",
                        list.max_width, list.max_height, current.scale
                    ));
                }
            }
            (Some("fbset"), "mode" | "database") => {
                let (index, next) = list
                    .mode_list()
                    .find(|(_, m)| (m.width, m.height) != (w, h))
                    .ok_or_else(|| io::Error::other("no other mode"))?;
                expected = index;
                let (x, y) = (next.width, next.height);
                if id == "mode" {
                    let arg = args
                        .iter_mut()
                        .find(|a| *a == "{mode}")
                        .ok_or_else(|| io::Error::other("missing mode argument"))?;
                    *arg = format!("{x}x{y}").into();
                } else {
                    // Synthetic timings for X output only. SET_MODE receives just the index.
                    let mut data = b"mode \"m\xff\"\n".to_vec();
                    data.extend(format!("geometry {x} {y} {x} {y} 32\ntimings 40000 48 16 33 10 96 2\nendmode\n").bytes());
                    fs::write(scratch.join(OsStr::from_bytes(b"d\xfe")), data)?;
                    out = format!(
                        "Modeline \"{x}x{y}\" 25.000 {x} {} {} {} {y} {} {} {} -HSync -VSync\n",
                        x + 16,
                        x + 112,
                        x + 160,
                        y + 10,
                        y + 12,
                        y + 45
                    );
                }
            }
            _ => return Err(io::Error::other("unknown display case")),
        }
        if !out.is_empty() {
            check(
                golden.out == format!("{{{id}}}\n").as_bytes(),
                "wrong display placeholder",
            )?;
            golden.out = out.into_bytes();
        }
        Ok(Self {
            id,
            scratch,
            tty,
            original,
            layout,
            mode: list.current,
            expected,
        })
    }

    pub fn run<T>(
        &self,
        execute: impl FnOnce() -> Result<T, String>,
    ) -> io::Result<Result<T, String>> {
        let _keyboard = Injector::create(
            &[Capability {
                kind: kind::KEY,
                code: key::A,
                minimum: 0,
                maximum: 1,
            }],
            false,
        )
        .map_err(|e| io::Error::other(e.to_string()))?;
        let result = (|| {
            if matches!(
                self.id,
                "save-load" | "save-only" | "map-only" | "raw" | "default" | "reset" | "bad-map"
            ) {
                bitmap(SMALL, 12).install(&self.tty)?;
            }
            let result = execute();
            if result.is_ok() {
                self.verify()?
            }
            Ok(result)
        })();
        // Restore both even if the first operation fails or readback fails.
        let mut restored = Ok(());
        if !modes().is_ok_and(|m| m.current == self.mode) {
            restored = check(gpu::set_mode(self.mode) == 0, "mode restore failed");
        }
        if !Font::read(&self.tty).is_ok_and(|f| f == self.original) {
            restored = restored.and(self.original.install(&self.tty));
        }
        restored?;
        check(
            modes()?.current == self.mode
                && Font::read(&self.tty)? == self.original
                && display_line()? == self.layout,
            "display restoration mismatch",
        )?;
        result
    }

    fn verify(&self) -> io::Result<()> {
        let list = modes()?;
        check(list.current == self.expected, "wrong mode")?;
        let m = list.current_mode().unwrap();
        check(
            display_line()?.starts_with(&format!("{}x{} ", m.width, m.height)),
            "mode does not match screen",
        )?;
        let live = Font::read(&self.tty)?;
        match self.id {
            "save-only" => {
                check(
                    fs::read(self.scratch.join("old.psf"))? == SMALL,
                    "wrong backup",
                )?;
                check(live == bitmap(SMALL, 12), "save changed font or map")?;
            }
            "map-only" => {
                let mut expected = bitmap(SMALL, 12);
                expected.map = vec![[0x2603, 65]];
                check(live == expected, "wrong map or changed bitmap")?;
            }
            "save-load" | "raw" => {
                let mut expected = bitmap(LARGE, 16);
                let mut saved = SMALL.to_vec();
                if self.id == "raw" {
                    expected.height = 12;
                    expected.map = vec![[0x2603, 65]];
                    saved[12] = 0; // PSF2 flags, no Unicode table for -o.
                    saved.truncate(32 + 256 * 12);
                }
                check(
                    fs::read(self.scratch.join("old.psf"))? == saved,
                    "wrong saved PSF",
                )?;
                check(live == expected, "wrong glyphs, height, or Unicode map")?;
            }
            "default" | "reset" => check(
                live == Font::default(),
                "expected built-in font and empty map",
            )?,
            "bad-map" => check(live == bitmap(SMALL, 12), "invalid map changed font")?,
            _ => check(live == self.original, "unexpected font change")?,
        }
        check(!fs::read("/dev/vcs1")?.is_empty(), "missing console screen")
    }
}
