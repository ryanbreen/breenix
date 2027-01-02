//! Text-free intent frames, drawn after the case verdict and its end checkpoint.
use crate::{gpu::{self, abi::{self, stream::encode}}, graphics, time};
use std::vec::Vec;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Layout {
    pub scale: u32,
    pub picture: [u32; 4],
    pub border: Option<[u32; 4]>,
    tiles: Vec<([u32; 4], [u32; 4])>,
}

fn centered(mode: [u32; 2], size: [u32; 2], scale: u32,
    mut tiles: Vec<([u32; 4], [u32; 4])>) -> Layout
{
    let [w, h] = size;
    let (x, y) = ((mode[0] - w) / 2, (mode[1] - h) / 2);
    for (dst, _) in &mut tiles { dst[0] += x; dst[1] += y; }
    Layout { scale, picture: [x, y, w, h],
        border: Some([x - 2, y - 2, w + 4, h + 4]), tiles }
}

/// U11: pack whole source cells into bands, then pages, without resampling.
pub(super) fn layout(picture: [u32; 2], mode: [u32; 2], cells: &[[u32; 4]])
    -> Result<Vec<Layout>, &'static str>
{
    let [w, h] = picture;
    let [mw, mh] = mode;
    if w == 0 || h == 0 || mw <= 64 || mh <= 64 || [w, h, mw, mh].iter().any(|&v| v > 16384) {
        return Err("intent-dimensions");
    }
    if picture == mode {
        return Ok(vec![Layout { scale: 1, picture: [0, 0, w, h], border: None,
            tiles: vec![([0, 0, w, h], [0, 0, w, h])] }]);
    }
    let scale = ((mw - 64) / w).min((mh - 64) / h);
    if scale > 0 || (w <= mw - 4 && h <= mh - 4) {
        let scale = scale.max(1);
        return Ok(vec![centered(mode, [w*scale, h*scale], scale,
            vec![([0, 0, w*scale, h*scale], [0, 0, w, h])])]);
    }
    let (bw, bh) = (mw - 4, mh - 4);
    let mut source = cells.to_vec();
    if source.is_empty() {
        if w <= bw && u64::from(w)*u64::from(h) > u64::from(bw)*u64::from(bh) {
            // Without fixture boundaries, pages end on whole source rows.
            for y in (0..h).step_by(bh as usize) { source.push([0, y, w, bh.min(h-y)]); }
        } else {
            // Wide strips retain their full height. Other folds use small cells;
            // fixture panels supply their actual column/row boundaries instead.
            let (cw, ch) = if h <= bh && w > bw { (bw, h) } else { (32.min(w), 32.min(h)) };
            for y in (0..h).step_by(ch as usize) { for x in (0..w).step_by(cw as usize) {
                source.push([x, y, cw.min(w-x), ch.min(h-y)]);
            } }
        }
    }
    let mut result = Vec::new();
    let (mut x, mut y, mut row_h, mut width) = (0, 0, 0, 0);
    let mut tiles = Vec::new();
    for src in source {
        let [sx, sy, sw, sh] = src;
        if sw == 0 || sh == 0 || sx+sw > w || sy+sh > h || sw > bw || sh > bh {
            return Err("intent-cell");
        }
        if x + sw > bw { x = 0; y += row_h; row_h = 0; }
        if y + sh > bh {
            result.push(centered(mode, [width, y+row_h], 1, std::mem::take(&mut tiles)));
            x = 0; y = 0; row_h = 0; width = 0;
        }
        tiles.push(([x, y, sw, sh], src));
        x += sw; width = width.max(x); row_h = row_h.max(sh);
    }
    if !tiles.is_empty() { result.push(centered(mode, [width, y+row_h], 1, tiles)); }
    Ok(result)
}

pub(super) fn samples(_: [u32; 2], layout: Layout) -> Vec<([u32; 4], [u32; 4])> { layout.tiles }

const MANIFEST: &str = include_str!("../../../scripts/metal/intent-pictures.tsv");

pub(super) fn picture_pages(suite: &str, case: &str, source: [u32; 2], mode: [u32; 2])
    -> Result<Vec<Layout>, &'static str>
{
    let row = MANIFEST.lines().filter(|s| !s.starts_with('#')).find(|s| {
        let mut f = s.split('\t'); f.next(); f.next() == Some(suite) && f.next() == Some(case)
    }).ok_or("intent-inventory")?;
    let fields: Vec<_> = row.split('\t').collect();
    let mut cells = Vec::new();
    if fields[7] != "-" {
        let expected = [fields[3].parse().map_err(|_| "intent-inventory")?,
            fields[4].parse().map_err(|_| "intent-inventory")?];
        if source != expected { return Err("intent-panel-dimensions"); }
        let cuts = |s: &str| s.split(',').map(|n| n.parse::<u32>().map_err(|_| "intent-inventory"))
            .collect::<Result<Vec<_>, _>>();
        let (xs, ys) = (cuts(fields[7])?, cuts(fields[8])?);
        for y in ys.windows(2) { for x in xs.windows(2) {
            cells.push([x[0], y[0], x[1]-x[0], y[1]-y[0]]);
        } }
    }
    layout(source, mode, &cells)
}

pub(super) fn configured(suite: &str) -> bool {
    matches!(suite, "gpu" | "breengel")
        && ["/proc/breenix/screen-proof", "/etc/breenix/screen-proof"].iter()
            .filter_map(|path| std::fs::read_to_string(path).ok()).any(|s| s.trim() == "on")
}

pub(super) fn pace_ms() -> u64 {
    ["/proc/breenix/pace", "/etc/breenix/pace"].iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .find_map(|s| s.trim().parse::<u32>().ok()).map(u64::from)
        .unwrap_or_else(|| MANIFEST.lines().find_map(|line| line.strip_prefix("# hold-ms "))
            .and_then(|ms| ms.trim().parse().ok()).expect("intent hold in inventory"))
}

pub(super) fn streams(source: [u32; 2], mode: [u32; 2], target: u64, texture: u64, layout: Layout)
    -> Result<Vec<Vec<u32>>, &'static str>
{
    let mut stream = Vec::new();
    encode::begin(&mut stream, target);
    encode::clear(&mut stream, 0xFF5A_5A5A);
    let mut light = Vec::new();
    for y in (0..mode[1]).step_by(16) {
        for x in (0..mode[0]).step_by(16) {
            if (x / 16 + y / 16) % 2 == 1 {
                light.push([x as i32, y as i32,
                    (x + 16).min(mode[0]) as i32, (y + 16).min(mode[1]) as i32]);
            }
        }
    }
    encode::draw(&mut stream, abi::pipeline::SOLID, 0xFF7A_7A7A, &light);
    if let Some([x, y, w, h]) = layout.border {
        // Paint only the border white. A folded page can have an unoccupied
        // tail inside its bounding box; keep that space the panel's navy.
        let (left, top, right, bottom) = (x as i32, y as i32, (x+w) as i32, (y+h) as i32);
        encode::draw(&mut stream, abi::pipeline::SOLID, 0xFFFF_FFFF, &[
            [left, top, right, top+2], [left, bottom-2, right, bottom],
            [left, top+2, left+2, bottom-2], [right-2, top+2, right, bottom-2],
        ]);
        encode::draw(&mut stream, abi::pipeline::SOLID, 0xFF0C_131F,
            &[[left+2, top+2, right-2, bottom-2]]);
    }
    let mut streams = vec![stream];
    let steps = abi::stream::steps(abi::pipeline::NEAREST_SCALED, false).ok_or("intent-pipeline")?;
    // That is the most that a device counts. A second pass's price is more than what the commands and the tiles count
    // beside their own.
    let capacity = (abi::limits::WORK - 2 * abi::limits::PASS) / steps;
    let mut remaining = capacity;
    let mut batch = Vec::new();
    let push_batch = |streams: &mut Vec<Vec<u32>>, batch: &mut Vec<abi::draw::Instance>| {
        let mut stream = Vec::new();
        encode::begin(&mut stream, target);
        abi::draw::encode(&mut stream, abi::pipeline::NEAREST_SCALED, 0, texture, 0, 0, batch);
        streams.push(stream);
        batch.clear();
    };
    for (dst, src) in samples(source, layout) {
        let mut params = [0; 16];
        for (slot, value) in params.iter_mut().zip(dst.iter().chain(&src)) { *slot = *value; }
        let [x, y, w, h] = dst;
        let rows = (capacity / u64::from(w)) as u32;
        for offset in (0..h).step_by(rows as usize) {
            let height = rows.min(h - offset);
            let pixels = u64::from(w) * u64::from(height);
            if pixels > remaining {
                push_batch(&mut streams, &mut batch);
                remaining = capacity;
            }
            // Clip only the draw rectangle; the source mapping stays the whole tile's.
            batch.push(abi::draw::Instance { rect: [x as i32, (y + offset) as i32,
                (x + w) as i32, (y + offset + height) as i32], params });
            remaining -= pixels;
        }
    }
    if !batch.is_empty() { push_batch(&mut streams, &mut batch); }
    Ok(streams)
}

include!("suite_intent_frame.rs");

impl Frame {
    fn present(&mut self, image: libimg::Decoded<'_>, mode: abi::Mode, layout: Layout) -> Result<(), &'static str> {
        let source = [image.width(), image.height()];
        let context = self.context.insert(bgl::Context::new().map_err(|_| "intent-context")?);
        let handle = context.handle();
        let start = super::monotonic_ns().ok_or("intent-clock")?;
        loop {
            let (r, counters) = gpu::counters(handle);
            if r != 0 { return Err("intent-counters"); }
            match counters.state {
                abi::context_state::LIVE => break,
                abi::context_state::WARMING => {},
                _ => return Err("intent-context-state"),
            }
            if super::monotonic_ns().ok_or("intent-clock")? - start >= 10_000_000_000 {
                return Err("intent-warmup-timeout");
            }
            time::sleep_ms(5).map_err(|_| "intent-warmup-sleep")?;
        }
        self.texture = bgl::Texture::from_decoded(context, image).map_err(|_| "intent-upload")?.into_resource().0;
        self.target = gpu::scanout_target_create(abi::format::B8G8R8A8, mode.width, mode.height).map_err(|_| "intent-target")?;
        for stream in streams(source, [mode.width, mode.height], self.target, self.texture, layout)? {
            let (r, submitted) = gpu::submit(handle, &stream);
            if r != 0 { return Err("intent-submit"); }
            if gpu::wait(handle, submitted.fence, 10_000_000_000).0 != 0 { return Err("intent-wait"); }
        }
        let (r, presented) = gpu::present(handle, self.target);
        let success = crate::suite_gpu_backend::backend_values(gpu::caps().1.backend).ok_or("intent-backend")?.success;
        if r != 0 || presented.answer != success { return Err("intent-present"); }
        Ok(())
    }

    fn snapshot(&self, suite: &str, case: &str, checkpoint: &str, mode: abi::Mode,
        visible_since: &mut Option<i128>) -> Result<([u8; 32], abi::Mode, abi::Mode), &'static str> {
        // Records name device IDs, not userspace handles. Resolve this target's
        // identity through its readback before comparing the latched binding.
        let mut probe = [0; 4];
        let mut expected = [0; abi::record::SIZE];
        if gpu::readback(self.target, [0, 0, 1, 1], &mut probe, 4, &mut expected) != 0 {
            return Err("intent-target-readback");
        }
        let mut pixels = Vec::new();
        let len = mode.width as usize * mode.height as usize * 4;
        pixels.try_reserve_exact(len).map_err(|_| "intent-allocation")?;
        pixels.resize(len, 0);
        let mut record = [0; abi::record::SIZE];
        let crc = if gpu::caps().1.backend == abi::backend::GK208 {
            super::screen::observe_checkpoint(suite,case,checkpoint,&mut pixels,&mut record).map_err(|_|"intent-readback")?
        } else {
            if gpu::readback(0, [0, 0, mode.width, mode.height], &mut pixels, mode.width * 4, &mut record) != 0 {
                return Err("intent-readback");
            }
            None
        };
        super::screen::validate(&record, mode, gpu::caps().1.backend, 0)?;
        for at in [abi::record::CONTEXT, abi::record::RESOURCE, abi::record::GENERATION] {
            if record[at..at+8] != expected[at..at+8] { return Err("intent-binding"); }
        }
        let observed = super::monotonic_ns();
        // CRC collection starts with the latched binding pinned. Its elapsed
        // time uses truncated microsecond readings, so credit one us less.
        let crc_us = crc.as_deref().and_then(|bytes| abi::screen_crc::Record::decode(bytes).ok())
            .map_or(0, |record| record.elapsed_us.saturating_sub(1));
        *visible_since = observed.map(|ns| ns - i128::from(crc_us) * 1_000);
        let hash = super::screen::canonical_hash(&mut pixels, mode)?;
        super::screen::capture_intent(suite, case, checkpoint, mode, hash, &pixels)?;
        if let Some(bytes) = crc { super::screen::intent_crc(bytes)?; }
        Ok((hash, mode, mode))
    }
}

pub(super) fn hold_page<E>(pace: u64, visible_since: Option<i128>, upload: impl FnOnce(), now: impl Fn() -> Option<i128>,
    wait: impl FnOnce(u64) -> Result<(), E>) -> Result<(), E>
{
    let started = visible_since.or_else(&now);
    upload();
    let elapsed_ns = started.zip(now()).map_or(0, |(start, end)| (end - start).max(0));
    // Round elapsed time down so the whole hold still meets the configured pace.
    let elapsed_ms = u64::try_from(elapsed_ns / 1_000_000).unwrap_or(u64::MAX);
    let remaining = pace.saturating_sub(elapsed_ms);
    if remaining != 0 { wait(remaining)?; }
    Ok(())
}

pub(super) fn show(suite: &str, case: &str, picture: &super::JudgedFrame, pace: u64,
    mut upload: impl FnMut())
{
    let mut display = Display { stage: suite == "breengel", taken: false };
    let mut uploaded = false;
    let result = display.takeover().and_then(|mode| {
        let header = picture.source_header.as_ref().ok_or("intent-image-record")?;
        let image = libimg::Decoded::from_judged_record(header, &picture.pixels)?;
        let plans = picture_pages(suite, case, [image.width(), image.height()], [mode.width, mode.height])?;
        let count = plans.len();
        for (i, plan) in plans.into_iter().enumerate() {
            let checkpoint = if count == 1 { "intent".into() } else { std::format!("intent-p{}", i+1) };
            let mut frame = Frame::new();
            let mut visible_since = None;
            let captured = frame.present(image.clone(), mode, plan)
                .and_then(|()| frame.snapshot(suite, case, &checkpoint, mode, &mut visible_since));
            super::screen::emit_intent(suite, case, &checkpoint, captured);
            if hold_page(pace, visible_since, || {
                upload();
                uploaded = true;
            }, super::monotonic_ns, time::sleep_ms).is_err() {
                super::emit(&std::format!("SUITE {suite} ERROR intent hold failed for {case} {checkpoint}"));
            }
        }
        Ok(())
    });
    if let Err(error) = result {
        super::screen::emit(&super::screen::format_record(suite, case, "intent", Err(error)));
    }
    if !uploaded { upload(); }
}
