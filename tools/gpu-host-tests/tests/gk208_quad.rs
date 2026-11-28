extern crate alloc;
extern crate gpu_abi as real_gpu_abi;
extern crate self as gpu_abi;

pub use real_gpu_abi::*;

#[path = "../../../kernel/src/gpu/gk208/caps.rs"]
pub mod caps;
#[path = "../../../kernel/src/gpu/gk208/encode.rs"]
pub mod encode;
#[path = "../../../kernel/src/gpu/gk208/gr/shaders.rs"]
pub mod shaders;

pub mod float {
    use std::cell::Cell;

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Counts {
        pub coordinates: usize,
        pub colours: usize,
        pub viewport: usize,
    }
    thread_local! { static COUNTS: Cell<Counts> = Cell::new(Counts::default()); }

    pub fn take() -> Counts {
        COUNTS.with(|counts| counts.replace(Counts::default()))
    }

    // Delegate to the real arithmetic after observing the encoder's calls.
    pub fn ratio_bits(numerator: u32, denominator: u32) -> u32 {
        COUNTS.with(|counts| {
            let mut value = counts.get();
            // None of the test surface dimensions is 255.
            if denominator == 255 {
                value.colours += 1;
            } else {
                value.coordinates += 1;
            }
            counts.set(value);
        });
        real_gpu_abi::float::ratio_bits(numerator, denominator)
    }

    pub fn scaled_int_bits(numerator: i64, shift: u32) -> u32 {
        COUNTS.with(|counts| {
            let mut value = counts.get();
            // No surface axis is 2 pixels. Shift 1 computes a viewport half-extent.
            if shift == 1 {
                value.viewport += 1;
            } else {
                value.coordinates += 1;
            }
            counts.set(value);
        });
        real_gpu_abi::float::scaled_int_bits(numerator, shift)
    }
}

struct View(u32, u32);

impl stream::Resolver for View {
    fn target(&self, id: u64) -> Option<stream::TargetInfo> {
        (id == 1).then_some(stream::TargetInfo {
            width: self.0,
            height: self.1,
            format: format::B8G8R8A8,
            invalid: false,
        })
    }

    fn source(&self, _: u64) -> Option<stream::SourceInfo> {
        None
    }

    fn buffer_size(&self, _: u64) -> Option<u64> {
        None
    }

    fn buffer_rect(&self, _: u64, _: u64) -> [i32; 4] {
        panic!("the inline draw has no rectangle buffer")
    }
}

impl encode::Bindings for View {
    fn render_target(&self, id: u64) -> Option<encode::Target> {
        let target = stream::Resolver::target(self, id)?;
        Some(encode::Target {
            id: 1,
            address: 0x400000,
            width: target.width,
            height: target.height,
            format: target.format,
            tile_mode: 0,
        })
    }

    fn sampled_source(&self, _: u64) -> Option<encode::Target> {
        None
    }
}

#[test]
fn quad_converts_four_coordinates_and_emits_exact_vertices() {
    let fixtures: &[(u32, u32, &[[i32; 4]])] = &[
        (64, 64, &[[0, 0, 64, 64], [1, 2, 17, 31]]),
        (
            319,
            197,
            &[[0, 0, 319, 197], [17, 25, 123, 191], [159, 98, 160, 99]],
        ),
        (2560, 1600, &[[1279, 799, 1281, 801], [0, 0, 1, 1]]),
    ];
    for &(width, height, rects) in fixtures {
        let mut words = Vec::new();
        stream::encode::begin(&mut words, 1);
        stream::encode::draw(&mut words, pipeline::SOLID, 0xff123456, rects);

        let frame = encode::translate_resident(words.as_slice(), &View(width, height)).unwrap();
        assert_eq!(frame.chunks.len(), 1);
        assert_eq!(
            float::take(),
            float::Counts {
                coordinates: rects.len() * 4,
                colours: 4,
                viewport: 2
            }
        );
        let words = &frame.chunks[0].words;
        let mut at = 0;
        let mut vertex_start = None;
        while at < words.len() {
            let header = words[at];
            let size = (header >> 16 & 0x1fff) as usize;
            assert!(size > 0 && at + size < words.len());
            if (header & 0x1fff) * 4 == 0x1c00 {
                assert!(vertex_start.replace(words[at + 3] as usize).is_none());
            }
            at += size + 1;
        }
        let vertex_start = vertex_start.expect("no vertex array");
        let coord = |pixel: i32, extent: u32| {
            let numerator = i64::from(pixel) * 2 - i64::from(extent);
            real_gpu_abi::float::ratio_bits(numerator.unsigned_abs() as u32, extent)
                | if numerator < 0 { 1 << 31 } else { 0 }
        };
        let mut expected = Vec::new();
        for &[x0, y0, x1, y1] in rects {
            for [x, y] in [[x0, y0], [x1, y0], [x1, y1], [x0, y0], [x1, y1], [x0, y1]] {
                for word in [coord(x, width), coord(y, height), 0, 0x3f800000, 0, 0, 0, 0] {
                    expected.extend(word.to_le_bytes());
                }
            }
        }
        assert_eq!(
            &frame.data[vertex_start..vertex_start + expected.len()],
            expected
        );
    }
}
