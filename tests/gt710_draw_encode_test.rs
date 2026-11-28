/*******************************************************************************
    Copyright (c) 2020, NVIDIA CORPORATION. All rights reserved.

    Permission is hereby granted, free of charge, to any person obtaining a
    copy of this software and associated documentation files (the "Software"),
    to deal in the Software without restriction, including without limitation
    the rights to use, copy, modify, merge, publish, distribute, sublicense,
    and/or sell copies of the Software, and to permit persons to whom the
    Software is furnished to do so, subject to the following conditions:

    The above copyright notice and this permission notice shall be included in
    all copies or substantial portions of the Software.

    THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
    IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
    FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.  IN NO EVENT SHALL
    THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
    LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
    FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
    DEALINGS IN THE SOFTWARE.

*******************************************************************************/

//! Literal A197 packets from MIT open-gpu-doc cla197.h at
//! 9fdf5c4062007929d9f4e6cbad9c9771fe61b880: RT 0x800, viewport 0xa00,
//! scissor 0xe00, vertex fetch 0x1c00, programs 0x2040/0x2140, CB 0x2380.
extern crate alloc;
#[allow(dead_code)] // Other committed catalogue programs have their own users in the kernel.
#[path = "../kernel/src/gpu/gk208/gr/shaders.rs"]
mod shaders;
#[path = "../kernel/src/gpu/gk208/encode.rs"]
pub mod encode;
#[path = "../kernel/src/gpu/gk208/caps.rs"]
pub mod caps;
use gpu_abi::{format, pipeline, stream::{self, Resolver, TargetInfo, SourceInfo}};

struct View(u32);
impl Resolver for View {
    fn target(&self, h: u64) -> Option<TargetInfo> {
        (h == 1).then_some(TargetInfo { width: 64, height: 64, format: self.0, invalid: false })
    }
    fn source(&self, _: u64) -> Option<SourceInfo> { None }
    fn buffer_size(&self, _: u64) -> Option<u64> { None }
    fn buffer_rect(&self, _: u64, _: u64) -> [i32; 4] { panic!("no buffer") }
}
impl encode::Bindings for View {
    fn sampled_source(&self, _: u64) -> Option<encode::Target> { None }
    fn render_target(&self, h: u64) -> Option<encode::Target> {
        self.target(h).map(|t| encode::Target { id: 19, address: 0x2_0000_0000,
            width: t.width, height: t.height, format: t.format, tile_mode: 0x30 })
    }
}
fn frame() -> Vec<u32> {
    let mut w = Vec::new();
    stream::encode::begin(&mut w, 1);
    stream::encode::draw(&mut w, pipeline::SOLID, 0xff0000ff, &[[0, 0, 32, 32]]);
    // A BGL clip stack emits its current intersection on push and restores it on pop.
    w.extend([stream::cmd::SCISSOR, 6, 8, 12, 48, 56]);
    w.extend([stream::cmd::SCISSOR, 6, 16, 20, 40, 44]);
    stream::encode::draw(&mut w, pipeline::SOLID, 0xff00ff00, &[[0, 0, 64, 64]]);
    w.extend([stream::cmd::SCISSOR, 6, 8, 12, 48, 56]);
    stream::encode::draw(&mut w, pipeline::SOLID, 0xffff0000, &[[32, 32, 64, 64]]);
    w
}
fn packets(words: &[u32]) -> Vec<(u32, Vec<u32>)> {
    let mut p = Vec::new(); let mut at = 0;
    while at < words.len() {
        let h = words[at]; let n = ((h >> 16) & 0x1fff) as usize;
        assert_eq!(h >> 29, 1); assert_eq!((h >> 13) & 7, 0);
        assert!(n > 0 && at + n < words.len());
        p.push(((h & 0x1fff) * 4, words[at+1..at+1+n].to_vec()));
        at += n + 1;
    }
    p
}
#[test]
fn three_solids_bind_native_layout_scissors_programs_and_instance_bytes() {
    for (format, code) in [(format::B8G8R8A8, 0xcf), (format::R8G8B8A8, 0xd5)] {
        let mut f = encode::translate(frame().as_slice(), &View(format)).unwrap();
        f.relocate(0x3_0000_0000).unwrap();
        assert_eq!(f.chunks.len(), 3);
        let scissors = [[0,0,64,64], [16,20,40,44], [8,12,48,56]];
        let rectangles = [[0,0,32,32], [16,20,40,44], [32,32,48,56]];
        let colours = [[0.,0.,1.,1.], [0.,1.,0.,1.], [1.,0.,0.,1.]];
        for (i, chunk) in f.chunks.iter().enumerate() {
            assert_eq!(chunk.target, 19);
            assert_eq!(chunk.source, None);
            let p = packets(&chunk.words);
            assert!(p.contains(&(0x800, vec![2,0,64,64,code,0x30,1,0,0])));
            assert!(p.contains(&(0xa00, vec![0x42000000,0x42000000,0x3f800000,0x42000000,0x42000000,0])));
            let [x0,y0,x1,y1] = scissors[i];
            assert!(p.contains(&(0xe00, vec![1,x0 | x1<<16,y0 | y1<<16])));
            assert!(p.contains(&(0x1608, vec![3,0x100000])));
            assert!(p.contains(&(0x2040, vec![0x11,0x30])));
            assert!(p.contains(&(0x2140, vec![0x51,0x1b0])));
            assert!(p.contains(&(0x214c, vec![4])));
            for method in [0x1538,0x12cc,0x12e8,0x1380,0x1594,0x19bc] {
                assert!(p.contains(&(method,vec![0])));
            }
            assert!(p.contains(&(0x2490, vec![1]))); // fragment constant slot 0
            assert!(p.contains(&(0xd74, vec![0,6])));
            let vb = p.iter().find(|(m,_)| *m == 0x1c00).unwrap().1.clone();
            assert_eq!(vb[0], 0x1020); assert_eq!(vb[1], 3);
            let offset = vb[2] as usize;
            let [x0,y0,x1,y1] = rectangles[i];
            let mut expected = Vec::new();
            for [x,y] in [[x0,y0],[x1,y0],[x1,y1],[x0,y0],[x1,y1],[x0,y1]] {
                for v in [x as f32/32.-1.,y as f32/32.-1.,0.,1.,0.,0.,0.,0.] {
                    expected.extend(v.to_le_bytes());
                }
            }
            assert_eq!(&f.data[offset..offset+192], expected);
            let cb = &p.iter().find(|(m,_)| *m == 0x2380).unwrap().1;
            assert_eq!(&cb[..2], &[256,3]);
            let expected: Vec<u8> = colours[i].into_iter().flat_map(f32::to_le_bytes).collect();
            assert_eq!(&f.data[cb[2] as usize..cb[2] as usize+16], expected);
        }
        assert_eq!(&f.data[0x1001b0..0x100200], shaders::PIPELINE_SOLID_HEADER);
        assert_eq!(&f.data[0x100200..0x100230], shaders::PIPELINE_SOLID_CODE);
    }
}
#[test]
fn invalid_tail_and_unsupported_pipeline_emit_nothing() {
    let mut w = frame(); w.extend([stream::cmd::DRAW, 9, pipeline::SOLID, 0, 1, 9, 2, 1, 3]);
    assert!(encode::translate(w.as_slice(), &View(format::B8G8R8A8)).is_err());
    let mut w = frame(); w.extend([0xffff, 2]);
    assert!(encode::translate(w.as_slice(), &View(format::B8G8R8A8)).is_err());
    let mut w = Vec::new(); stream::encode::begin(&mut w, 1);
    // G16: catalogue IDs 0..16 are admitted; use the first unassigned ID.
    stream::encode::draw(&mut w, 17, 0, &[[0,0,4,4]]);
    assert_eq!(encode::pipeline_refusal(w.as_slice()), Some(stream::Refusal { index: 1, error: stream::error::BAD_PIPELINE }));
    assert!(encode::translate(w.as_slice(), &View(format::B8G8R8A8)).is_err());
    let mut w = Vec::new(); stream::encode::begin(&mut w, 1);
    stream::encode::draw(&mut w, u32::MAX, 0, &[[0,0,4,4]]);
    assert_eq!(encode::pipeline_refusal(w.as_slice()), Some(stream::Refusal { index: 1, error: stream::error::BAD_PIPELINE }));
    assert!(encode::translate(w.as_slice(), &View(format::B8G8R8A8)).is_err());
}

#[test]
fn frame_retirement_does_not_retire_the_channels_vab_area() {
    let quarantine=0x1800_0000;
    for base in [0x3_0000_0000,0x3_0020_0000] {
        let mut f=encode::translate(frame().as_slice(),&View(format::B8G8R8A8)).unwrap();
        f.relocate(base).unwrap();
        for chunk in f.chunks {
            let words=encode::channel_words(&chunk.words,quarantine).unwrap();
            let packets=packets(&words);
            let vab=packets.iter().find(|(m,_)|*m==0x17bc).unwrap();
            assert_eq!(vab.1,[0,quarantine as u32,3]);
            let code=packets.iter().find(|(m,_)|*m==0x1608).unwrap();
            assert_eq!(u64::from(code.1[0])<<32|u64::from(code.1[1]),base+(1<<20));
            assert!(encode::channel_words(&chunk.words,quarantine+4096).is_err());
            assert!(encode::channel_words(&chunk.words,0).is_err());
            assert!(encode::channel_words(&chunk.words[..chunk.words.len()-1],quarantine).is_err());
        }
    }
}

#[test]
fn fully_clipped_frame_keeps_its_fenced_noop_without_a_vab_binding() {
    let mut words=Vec::new();
    stream::encode::begin(&mut words,1);
    words.extend([stream::cmd::SCISSOR,6,128,128,192,192]);
    stream::encode::draw(&mut words,pipeline::SOLID,0xff123456,&[[0,0,64,64]]);
    let f=encode::translate(words.as_slice(),&View(format::B8G8R8A8)).unwrap();
    assert_eq!(f.chunks.len(),1);assert_eq!(f.chunks[0].target,19);
    assert!(f.chunks[0].words.is_empty());
    assert!(encode::channel_words(&f.chunks[0].words,0x1800_0000).unwrap().is_empty());
}

#[test]
fn probe_batches_preserve_every_draw_and_relocation_with_one_vab_binding() {
    let mut f = encode::translate(frame().as_slice(), &View(format::B8G8R8A8)).unwrap();
    f.relocate(0x3_0000_0000).unwrap();
    let expected: Vec<_> = f.chunks.iter().flat_map(|c| packets(&c.words)).filter(|(m,_)| *m != 0x17bc).collect();
    let mut batched = encode::translate(frame().as_slice(), &View(format::B8G8R8A8)).unwrap();
    batched.batch_draws(1400).unwrap();
    assert!(batched.chunks.len() < 3);
    batched.relocate(0x3_0000_0000).unwrap();
    let actual: Vec<_> = batched.chunks.iter().flat_map(|c| packets(&c.words)).filter(|(m,_)| *m != 0x17bc).collect();
    assert_eq!(actual, expected);
    for c in &batched.chunks {
        assert!(c.words.len() <= 1400);
        assert_eq!(packets(&c.words).iter().filter(|(m,_)| *m == 0x17bc).count(), 1);
        encode::channel_words(&c.words, 0x200000).unwrap();
    }
}

#[test]
fn bootstrap_parking_storage_fits_the_encoded_catalogue_and_state() {
    let target = encode::Target { id: 1, address: 0x800000, width: 1, height: 1,
        format: format::B8G8R8A8, tile_mode: 0 };
    let source = encode::Target { id: 2, address: 0x801000, ..target };
    let bytes = encode::parking_bytes(target, source).unwrap();
    for address in [0x200000, 0x3_0000_0000] {
        let (data, words) = encode::parking_frame(target, source, address, 0xa00000).unwrap();
        assert_eq!(bytes, data.len(), "bootstrap allocation must cover the actual parked frame");
        let p = packets(&words);
        assert!(!p.iter().any(|(m, _)| matches!(m, 0x1618 | 0xd74 | 0x1614)),
            "parking must not launch a draw");
        let code = &p.iter().find(|(m, _)| *m == 0x1608).unwrap().1;
        assert_eq!((u64::from(code[0]) << 32) | u64::from(code[1]), address);
        let cb = &p.iter().find(|(m, _)| *m == 0x2380).unwrap().1;
        let cb_address = (u64::from(cb[1]) << 32) | u64::from(cb[2]);
        assert!(cb_address >= address && cb_address + u64::from(cb[0]) <= address + bytes as u64);
    }
}

#[test]
fn parking_upload_is_complete_bounded_contiguous_and_stops_on_error() {
    let target = encode::Target { id: 1, address: 0x800000, width: 1, height: 1,
        format: format::B8G8R8A8, tile_mode: 0 };
    let source = encode::Target { id: 2, address: 0x801000, ..target };
    let address = 0x3_0000_0000;
    let (data, _) = encode::parking_frame(target, source, address, 0xa00000).unwrap();
    let mut copied = Vec::new();
    let mut calls = 0;
    encode::upload_parking(address, &data, |va, bytes| {
        assert!(!bytes.is_empty() && bytes.len() <= 16384);
        assert_eq!(va, address + copied.len() as u64);
        copied.extend_from_slice(bytes);
        calls += 1;
        Ok(())
    }).unwrap();
    assert_eq!(copied, data);
    assert_eq!(calls, data.len().div_ceil(16384));
    let mut calls = 0;
    assert_eq!(encode::upload_parking(address, &vec![0x5a; 32769], |_, _| {
        calls += 1;
        if calls == 2 { Err("injected upload failure") } else { Ok(()) }
    }), Err("injected upload failure"));
    assert_eq!(calls, 2);
    for (va, bytes) in [(address, &[][..]), (u64::MAX - 2, &[1, 2, 3, 4][..])] {
        assert!(encode::upload_parking(va, bytes, |_, _| {
            panic!("invalid upload reached hardware")
        }).is_err());
    }
}

#[test]
fn shape_code_fits_parking_and_bounded_channel_uploads() {
    let target = encode::Target { id: 1, address: 0x800000, width: 1, height: 1,
        format: format::B8G8R8A8, tile_mode: 0 };
    let source = encode::Target { id: 2, address: 0x801000, ..target };
    let address = 0x3_0000_0000;
    let bytes = encode::parking_bytes(target, source).unwrap();
    let (data, _) = encode::parking_frame(target, source, address, 0xa00000).unwrap();
    assert_eq!(data.len(), bytes);
    let mut end = 0;
    for (offset, header, code, gprs) in [
        (shaders::PIPELINE_COVERAGE_SPANS_OFFSET, shaders::PIPELINE_COVERAGE_SPANS_HEADER, shaders::PIPELINE_COVERAGE_SPANS_CODE, shaders::PIPELINE_COVERAGE_SPANS_GPRS),
        (shaders::PIPELINE_LINE_OFFSET, shaders::PIPELINE_LINE_HEADER, shaders::PIPELINE_LINE_CODE, shaders::PIPELINE_LINE_GPRS),
        (shaders::PIPELINE_CIRCLE_FILL_OFFSET, shaders::PIPELINE_CIRCLE_FILL_HEADER, shaders::PIPELINE_CIRCLE_FILL_CODE, shaders::PIPELINE_CIRCLE_FILL_GPRS),
        (shaders::PIPELINE_CIRCLE_OUTLINE_OFFSET, shaders::PIPELINE_CIRCLE_OUTLINE_HEADER, shaders::PIPELINE_CIRCLE_OUTLINE_CODE, shaders::PIPELINE_CIRCLE_OUTLINE_GPRS),
        (shaders::PIPELINE_ROUNDED_RECT_OFFSET, shaders::PIPELINE_ROUNDED_RECT_HEADER, shaders::PIPELINE_ROUNDED_RECT_CODE, shaders::PIPELINE_ROUNDED_RECT_GPRS),
        (shaders::PIPELINE_GRADIENT_V_OFFSET, shaders::PIPELINE_GRADIENT_V_HEADER, shaders::PIPELINE_GRADIENT_V_CODE, shaders::PIPELINE_GRADIENT_V_GPRS),
        (shaders::PIPELINE_TRIANGLE_OFFSET, shaders::PIPELINE_TRIANGLE_HEADER, shaders::PIPELINE_TRIANGLE_CODE, shaders::PIPELINE_TRIANGLE_GPRS),
    ] {
        let program_end = offset + header.len() + code.len();
        assert_eq!((offset + header.len()) % 128, 0);
        assert!(end <= offset && program_end <= encode::DATA_START - (1 << 20));
        assert!(program_end <= bytes, "parking allocation must retain shape code");
        assert_eq!(&data[offset..offset + header.len()], header);
        assert_eq!(&data[offset + header.len()..program_end], code);
        assert!((4..=255).contains(&gprs));
        end = program_end;
    }
    let mut uploaded = Vec::new();
    encode::upload_parking(address, &data, |va, chunk| {
        // gr/channel.rs Session::upload rejects empty or >16 KiB payloads.
        assert!(!chunk.is_empty() && chunk.len() <= 16384);
        assert_eq!(va, address + uploaded.len() as u64);
        uploaded.extend_from_slice(chunk);
        Ok(())
    }).unwrap();
    assert_eq!(uploaded, data);
}

#[test]
fn compact_frame_preserves_payload_and_every_live_address() {
    let original = encode::translate(frame().as_slice(), &View(format::B8G8R8A8)).unwrap();
    let mut compact = encode::translate(frame().as_slice(), &View(format::B8G8R8A8)).unwrap();
    let removed = encode::DATA_START;
    let expected = original.data[removed..].to_vec();
    compact.compact().unwrap();
    assert_eq!(compact.data, expected, "frame must retain inputs, without a per-submit catalogue copy");
    let once = compact.data.clone();
    compact.compact().unwrap();
    assert_eq!(compact.data, once);
    let base = 0x3_0000_0000;
    compact.relocate(base).unwrap();
    for (a, b) in original.chunks.iter().zip(&compact.chunks) {
        let a = packets(&a.words);
        let b = packets(&b.words);
        assert_eq!(a.len(), b.len());
        for ((method, before), (other, after)) in a.iter().zip(&b) {
            assert_eq!(method, other);
            let mut expected = before.clone();
            match *method {
                0x17bc | 0x1608 => expected[..2].fill(0),
                0x2380 | 0x1c00 => {
                    let address = base + u64::from(before[2]) - removed as u64;
                    expected[1] = (address >> 32) as u32;
                    expected[2] = address as u32;
                }
                0x1f00 | 0x1574 | 0x155c => {
                    let address = base + u64::from(before[1]) - removed as u64;
                    expected[0] = (address >> 32) as u32;
                    expected[1] = address as u32;
                }
                _ => (),
            }
            assert_eq!(*after, expected, "method {method:#x}");
        }
    }
}

#[test]
fn native_requests_batch_ten_thousand_rectangles_without_losing_packets() {
    let mut words = Vec::new();
    stream::encode::begin(&mut words, 1);
    for colour in 0..100 {
        stream::encode::draw(&mut words, pipeline::SOLID,
                             0xff000000 | colour, &[[0, 0, 16, 16]; 100]);
    }
    let view = View(format::B8G8R8A8);
    let base = 0x3_0000_0000;
    let mut unbatched = encode::translate_resident(words.as_slice(), &view).unwrap();
    unbatched.compact().unwrap();
    unbatched.relocate(base).unwrap();
    let mut batched = encode::translate_resident(words.as_slice(), &view).unwrap();
    batched.compact().unwrap();
    batched.batch_draws(1400).unwrap();
    batched.relocate(base).unwrap();
    assert_eq!(batched.probe_mask, 0);
    assert!(batched.chunks.len() < unbatched.chunks.len());
    assert!(batched.chunks.iter().all(|chunk| chunk.words.len() <= 1400));
    let draw_packets = |frame: &encode::Frame| -> Vec<_> {
        frame.chunks.iter().flat_map(|chunk| packets(&chunk.words))
            .filter(|(method, _)| *method != 0x17bc).collect()
    };
    assert_eq!(draw_packets(&batched), draw_packets(&unbatched));
    assert_eq!(&batched.data[..], &unbatched.data[..]);
}

#[test]
fn frame_code_binding_uses_only_the_retained_channel_catalogue() {
    let target = encode::Target { id: 1, address: 0x800000, width: 1, height: 1,
        format: format::B8G8R8A8, tile_mode: 0 };
    let source = encode::Target { id: 2, address: 0x801000, ..target };
    let code = 0x3_0000_0000;
    let (_, parking) = encode::parking_frame(target, source, code, 0xa00000).unwrap();
    let mut f = encode::translate(frame().as_slice(), &View(format::B8G8R8A8)).unwrap();
    f.compact().unwrap();
    f.relocate(0x4_0000_0000).unwrap();
    f.batch_draws(1400).unwrap();
    for c in &mut f.chunks {
        let before = packets(&c.words);
        encode::channel_programs(&mut c.words, &parking).unwrap();
        for ((m, a), (n, b)) in before.into_iter().zip(packets(&c.words)) {
            assert_eq!(m, n);
            if m == 0x1608 { assert_eq!(b, vec![(code >> 32) as u32, code as u32]); }
            else { assert_eq!(a, b); }
        }
    }
    assert!(encode::channel_programs(&mut f.chunks[0].words, &[]).is_err());
    assert!(encode::channel_programs(&mut [0x20020600, 0], &parking).is_err());
    encode::channel_programs(&mut [], &parking).unwrap();
}

#[test]
fn retained_catalogue_contains_each_probe_variant() {
    let target = encode::Target { id: 1, address: 0x800000, width: 1, height: 1,
        format: format::B8G8R8A8, tile_mode: 0 };
    let source = encode::Target { id: 2, address: 0x801000, ..target };
    let (data, _) = encode::parking_frame(target, source, 0x3_0000_0000, 0xa00000).unwrap();
    for (offset, header, code) in [
        (0x2030, shaders::PROBE_INTEGER_OPS_HEADER, shaders::PROBE_INTEGER_OPS_CODE),
        (0x2430, shaders::PROBE_TEXEL_FETCH_HEADER, shaders::PROBE_TEXEL_FETCH_CODE),
        (shaders::PROBE_INT_00_OFFSET, shaders::PROBE_INT_00_HEADER, shaders::PROBE_INT_00_CODE),
        (shaders::PROBE_INT_01_OFFSET, shaders::PROBE_INT_01_HEADER, shaders::PROBE_INT_01_CODE),
        (shaders::PROBE_INT_02_OFFSET, shaders::PROBE_INT_02_HEADER, shaders::PROBE_INT_02_CODE),
        (shaders::PROBE_INT_03_OFFSET, shaders::PROBE_INT_03_HEADER, shaders::PROBE_INT_03_CODE),
        (shaders::PROBE_INT_04_OFFSET, shaders::PROBE_INT_04_HEADER, shaders::PROBE_INT_04_CODE),
        (shaders::PROBE_INT_05_OFFSET, shaders::PROBE_INT_05_HEADER, shaders::PROBE_INT_05_CODE),
        (shaders::PROBE_INT_06_OFFSET, shaders::PROBE_INT_06_HEADER, shaders::PROBE_INT_06_CODE),
        (shaders::PROBE_INT_07_OFFSET, shaders::PROBE_INT_07_HEADER, shaders::PROBE_INT_07_CODE),
        (shaders::PROBE_INT_08_OFFSET, shaders::PROBE_INT_08_HEADER, shaders::PROBE_INT_08_CODE),
        (shaders::PROBE_INT_09_OFFSET, shaders::PROBE_INT_09_HEADER, shaders::PROBE_INT_09_CODE),
        (shaders::PROBE_INT_10_OFFSET, shaders::PROBE_INT_10_HEADER, shaders::PROBE_INT_10_CODE),
        (shaders::PROBE_INT_11_OFFSET, shaders::PROBE_INT_11_HEADER, shaders::PROBE_INT_11_CODE),
        (shaders::PROBE_INT_12_OFFSET, shaders::PROBE_INT_12_HEADER, shaders::PROBE_INT_12_CODE),
        (shaders::PROBE_INT_13_OFFSET, shaders::PROBE_INT_13_HEADER, shaders::PROBE_INT_13_CODE),
        (shaders::PROBE_INT_14_OFFSET, shaders::PROBE_INT_14_HEADER, shaders::PROBE_INT_14_CODE),
        (shaders::PROBE_INT_15_OFFSET, shaders::PROBE_INT_15_HEADER, shaders::PROBE_INT_15_CODE),
        (shaders::PROBE_INT_16_OFFSET, shaders::PROBE_INT_16_HEADER, shaders::PROBE_INT_16_CODE),
        (shaders::PROBE_INT_17_OFFSET, shaders::PROBE_INT_17_HEADER, shaders::PROBE_INT_17_CODE),
        (shaders::PROBE_INT_18_OFFSET, shaders::PROBE_INT_18_HEADER, shaders::PROBE_INT_18_CODE),
        (shaders::PROBE_INT_19_OFFSET, shaders::PROBE_INT_19_HEADER, shaders::PROBE_INT_19_CODE),
        (shaders::PROBE_INT_20_OFFSET, shaders::PROBE_INT_20_HEADER, shaders::PROBE_INT_20_CODE),
        (shaders::PROBE_INT_21_OFFSET, shaders::PROBE_INT_21_HEADER, shaders::PROBE_INT_21_CODE),
        (shaders::PROBE_INT_22_OFFSET, shaders::PROBE_INT_22_HEADER, shaders::PROBE_INT_22_CODE),
        (shaders::PROBE_INT_23_OFFSET, shaders::PROBE_INT_23_HEADER, shaders::PROBE_INT_23_CODE),
        (shaders::PROBE_INT_24_OFFSET, shaders::PROBE_INT_24_HEADER, shaders::PROBE_INT_24_CODE),
    ] {
        assert_eq!(&data[offset..offset+80], header, "probe header at {offset:#x}");
        assert_eq!(&data[offset+80..offset+80+code.len()], code, "probe code at {offset:#x}");
    }
}
