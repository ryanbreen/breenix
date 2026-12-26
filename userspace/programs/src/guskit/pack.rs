//! A drawing as bytes: what a session sends to somebody who joins, and what a PNG has beside its picture
//! (`super::super::files`). Numbers are as in a message (`libcollab::wire`), places are those on the drawing, also
//! below 0, and nothing in it goes by the size of the picture.
//!
//! | what | how |
//! | --- | --- |
//! | the picture's corner | where its first pixel lies on the drawing |
//! | the pieces of the paper that are not white | how many, and for each its place in 64ths, and runs of pixels, each as 8 times its length and its kind: 0 white, 1 as the picture shows them, 2 one color, 3 a material with its color and the anchor of its pattern, and 4 a color for each |
//! | the things, the lowest first | how many, and for each its form with its points or its letters, its paints with how far it had moved when it got each, its box and how far it moved, and its marks |
use super::*;
use libcollab::wire::{put_area, put_count, put_int, put_paint, put_points, Reader};

const PIXELS: usize = (TILE * TILE) as usize;
/// The longest side of a thing, and the most pixels of one, that a drawing from elsewhere can have. A circle from one
/// corner to the other of the largest picture is twice as large as its diagonal, and a resize goes a little further.
const LONGEST: i32 = 1 << 15;
const LARGEST: i64 = 1 << 27;

fn put_place((x, y): Point, b: &mut Vec<u8>) { put_int(x, b); put_int(y, b); }
fn put_ink(ink: &Ink, b: &mut Vec<u8>) { put_paint(ink.paint.into(), b); put_place(ink.since, b); }

impl Drawing {
    /// All of it. `shown` is the RGB picture that goes with the bytes, if one does.
    pub fn to_bytes(&self, shown: Option<&[u8]>) -> Vec<u8> {
        let mut b = Vec::new();
        put_place(self.corner, &mut b);
        put_count(self.scene.paper.len() as u32, &mut b);
        for (at, tile) in self.scene.paper.iter() {
            put_place(*at, &mut b);
            self.put_tile(*at, tile, shown, &mut b);
        }
        put_count(self.scene.count as u32, &mut b);
        for (_, _, thing) in self.scene.chunks.iter().flat_map(|chunk| &chunk.things) { thing.put(&mut b); }
        b
    }
    /// The SHA-256 of all of it: the paper and each thing, in their order, also where another hides it. Neither the size
    /// of the picture nor the numbers of the things are in it, for a larger window and a new session change those alone.
    pub fn state(&self) -> [u8; 32] {
        *self.state.get_or_init(|| {
            let mut b = Vec::new();
            put_place(self.corner, &mut b);
            put_count(self.scene.paper.len() as u32, &mut b);
            for (at, tile) in self.scene.paper.iter() { put_place(*at, &mut b); b.extend_from_slice(&tile.digest()); }
            for chunk in &self.scene.chunks { b.extend(chunk.digests().iter().flatten()); }
            libpixcheck::sha256(&b)
        })
    }
    fn put_tile(&self, (i, j): Point, tile: &Canvas, shown: Option<&[u8]>, b: &mut Vec<u8>) {
        #[derive(PartialEq)]
        enum Kind { White, Shown, One([u8; 3]), Moves([u8; 3], u8, Point) }
        let picture = self.picture();
        let mut kinds: Vec<(Kind, usize)> = Vec::new();
        tile.each_run(None, |run| {
            let row = Area::new(i * TILE + run.x as i32, j * TILE + run.y as i32, run.width as i32, 1);
            let kind = if run.material != 0 { Kind::Moves(run.color, run.material, run.anchor) } else if run.color == [255; 3] { Kind::White } else if shown.is_some_and(|shown| row.shared(picture) == row && {
                let from = ((row.y - picture.y) as usize * picture.w as usize + (row.x - picture.x) as usize) * 3;
                shown[from..from + 3 * run.width].chunks_exact(3).all(|p| p == run.color)
            }) { Kind::Shown } else { Kind::One(run.color) };
            match kinds.last_mut() { Some((last, n)) if *last == kind => *n += run.width, _ => kinds.push((kind, run.width)) }
        });
        let mut i = 0;
        while let Some((kind, n)) = kinds.get(i) {
            // Colors that change all the time go without a length for each.
            let raw = kinds[i..].iter().take_while(|(kind, n)| *n < 3 && matches!(kind, Kind::One(_))).count();
            if raw > 1 {
                put_count(kinds[i..i + raw].iter().map(|(_, n)| *n as u32).sum::<u32>() << 3 | 4, b);
                for (kind, n) in &kinds[i..i + raw] { if let Kind::One(color) = kind { for _ in 0..*n { b.extend_from_slice(color); } } }
                i += raw;
                continue;
            }
            let head = |kind: u32, b: &mut Vec<u8>| put_count((*n as u32) << 3 | kind, b);
            match kind {
                Kind::White => head(0, b),
                Kind::Shown => head(1, b),
                Kind::One(color) => { head(2, b); b.extend_from_slice(color); }
                Kind::Moves(color, material, anchor) => { head(3, b); b.push(*material); b.extend_from_slice(color); put_place(*anchor, b); }
            }
            i += 1;
        }
    }
    /// The drawing that `to_bytes` gave, with the part of it that such a picture shows; `None` for bytes that are none.
    pub fn from_bytes(width: usize, height: usize, bytes: &[u8], shown: Option<&[u8]>) -> Option<Self> {
        let mut r = Reader::new(bytes);
        let corner = r.point().ok()?;
        let picture = Area::new(corner.0, corner.1, width as i32, height as i32);
        let mut scene = Scene::default();
        let mut paper = BTreeMap::new();
        for _ in 0..r.count().ok()? {
            let at = r.point().ok()?;
            // A place that a pixel of the drawing can have.
            if at.0.abs().max(at.1.abs()) > wire::FAR / TILE { return None; }
            paper.insert(at, Arc::new(tile(&mut r, at, picture, shown)?));
        }
        scene.paper = Arc::new(paper);
        for local in 1..=r.count().ok()? { scene.push(Id { peer: BEFORE, local }, Thing::take(&mut r)?); scene.last = local; }
        if !r.is_done() { return None; }
        let mut canvas = Canvas::new(width, height);
        scene.paint(&mut canvas, corner, picture, |_, _| true);
        let mut drawing = Self { canvas, scene, corner, state: OnceLock::new() };
        drawing.scene.press();
        Some(drawing)
    }
}
impl From<Canvas> for Drawing {
    /// A picture on the paper, with nothing on it.
    fn from(canvas: Canvas) -> Self {
        let (w, h) = canvas.dimensions();
        let mut scene = Scene::default();
        let whole = Area::new(0, 0, w as i32, h as i32);
        if !whole.is_empty() { scene.paper(whole, true, |tile, corner| tile.copy(&canvas, (-corner.0, -corner.1), &(0..TILE, 0..TILE))); }
        Self { canvas, scene, corner: (0, 0), state: OnceLock::new() }
    }
}
impl Chunk {
    fn digests(&self) -> &[[u8; 32]] {
        self.digests.get_or_init(|| self.things.iter().map(|(_, _, thing)| { let mut b = Vec::new(); thing.put(&mut b); libpixcheck::sha256(&b) }).collect())
    }
}
fn tile(r: &mut Reader<'_>, (i, j): Point, picture: Area, shown: Option<&[u8]>) -> Option<Canvas> {
    let mut tile = Canvas::new(TILE as usize, TILE as usize);
    let mut next = 0;
    while next < PIXELS {
        let head = r.count().ok()?;
        let (n, kind) = ((head >> 3) as usize, head & 7);
        if n == 0 || n > PIXELS - next { return None; }
        // The stretches of it on each row.
        let mut rows = Vec::new();
        let mut from = next;
        while from < next + n {
            let to = (next + n).min((from / TILE as usize + 1) * TILE as usize);
            let (y, x) = ((from / TILE as usize) as i32, (from % TILE as usize) as i32);
            rows.push((y, x..x + (to - from) as i32));
            from = to;
        }
        next += n;
        let mut pixels = |pixel: &mut dyn FnMut(i32, i32) -> Option<[u8; 3]>| -> Option<()> {
            for (y, x) in &rows { for x in x.clone() { let color = pixel(x, *y)?; tile.paint_rows((0, 0), &[(*y, x..x + 1)], Paint::plain(color), (0, 0)); } }
            Some(())
        };
        match kind {
            0 => {}
            1 => pixels(&mut |x, y| {
                let at = (i * TILE + x, j * TILE + y);
                if !picture.has(at) { return None; }
                let from = ((at.1 - picture.y) as usize * picture.w as usize + (at.0 - picture.x) as usize) * 3;
                shown?.get(from..from + 3)?.try_into().ok()
            })?,
            2 => { let color = r.array().ok()?; tile.paint_rows((0, 0), &rows, Paint::plain(color), (0, 0)); }
            3 => {
                let (material, color) = (r.u8().ok()?, r.array().ok()?);
                let anchor = r.point().ok()?;
                tile.paint_rows((0, 0), &rows, Paint::moving(material, color)?, anchor);
            }
            4 => pixels(&mut |_, _| r.array().ok())?,
            _ => return None,
        }
    }
    Some(tile)
}
impl Thing {
    fn put(&self, b: &mut Vec<u8>) {
        match &self.form {
            Form::Stroke(points) => { b.push(0); put_points(points, b); }
            Form::Shape(tool, points) => { b.push(*tool); put_points(points, b); }
            Form::Letters(parts) => {
                b.push(7);
                put_count(parts.len() as u32, b);
                for (area, coverage) in parts.iter() { put_area(*area, b); put_count(coverage.len() as u32, b); b.extend_from_slice(coverage); }
            }
        }
        let has = |on: bool, bit: u8| u8::from(on) << bit;
        b.extend_from_slice(&[self.width, has(self.line.is_some(), 0) | has(self.inside.is_some(), 1) | has(self.edge.is_some(), 2) | has(self.whole, 3)]);
        for ink in [self.line, self.inside].iter().flatten() { put_ink(ink, b); }
        if let Some((by, ink)) = &self.edge { b.push(*by); put_ink(ink, b); }
        put_area(self.to, b);
        put_place(self.shift, b);
        put_count(self.marks.len() as u32, b);
        for mark in &self.marks {
            put_area(mark.base, b);
            match &mark.what {
                What::Cut { points, width } => { b.extend_from_slice(&[0, *width]); put_points(points, b); }
                What::Pour { rows, ink, over } => {
                    b.push(if *over { 2 } else { 1 });
                    put_ink(ink, b);
                    put_count(rows.len() as u32, b);
                    let mut last = (0, 0);
                    for (y, x) in rows.iter() {
                        put_place((x.start - last.0, y - last.1), b);
                        put_count(x.len() as u32, b);
                        last = (x.start, *y);
                    }
                }
            }
        }
    }
    fn take(r: &mut Reader<'_>) -> Option<Self> {
        let points = |r: &mut Reader<'_>| Some(Arc::<[Point]>::from(r.points(usize::MAX).ok().filter(|points| !points.is_empty())?));
        let form = match r.u8().ok()? {
            0 => Form::Stroke(points(r)?),
            tool @ (2..=4 | 9) => Form::Shape(tool, points(r).filter(|points| if tool == 9 { points.len() > 1 } else { points.len() == 2 })?),
            7 => {
                let mut parts = Vec::new();
                for _ in 0..r.count().ok()? {
                    let area = r.area().ok()?;
                    let n = r.count().ok()? as usize;
                    let bytes = r.take(n).ok()?;
                    if !coverage::fits(bytes, u16::try_from(area.w).ok()?, u16::try_from(area.h).ok()?) { return None; }
                    parts.push((area, bytes.into()));
                }
                Form::Letters(parts.into())
            }
            _ => return None,
        };
        let ink = |r: &mut Reader<'_>| Some(Ink { paint: r.paint().ok()?.into(), since: r.point().ok()? });
        let [width, has] = r.array().ok()?;
        // As wide as in an operation (`Look`): a template on a large canvas has wider lines than anybody chooses.
        if width == 0 || has > 15 || has & 3 == 0 { return None; }
        let line = if has & 1 != 0 { Some(ink(r)?) } else { None };
        let inside = if has & 2 != 0 { Some(ink(r)?) } else { None };
        let edge = if has & 4 != 0 { Some((r.u8().ok().filter(|by| *by > 0)?, ink(r)?)) } else { None };
        let mut thing = Self::new(form, &Look { width, line: line.map(|ink| ink.paint.into()), inside: inside.map(|ink| ink.paint.into()), edge: None })?;
        (thing.inside, thing.edge, thing.line, thing.whole) = (inside, edge, line, has & 8 != 0);
        (thing.to, thing.shift) = (r.area().ok()?, r.point().ok()?);
        let fits = |a: Area| a.w <= LONGEST && a.h <= LONGEST && i64::from(a.w) * i64::from(a.h) <= LARGEST;
        for _ in 0..r.count().ok()? {
            let base = r.area().ok()?;
            let what = match r.u8().ok()? {
                0 => What::Cut { width: r.u8().ok()?.max(1), points: points(r)? },
                over @ (1 | 2) => {
                    let ink = ink(r)?;
                    let (mut rows, mut last) = (Vec::new(), (0i32, 0i32));
                    for _ in 0..r.count().ok()? {
                        let step = r.point().ok()?;
                        last = (last.0.checked_add(step.0)?, last.1.checked_add(step.1)?);
                        let long = r.count().ok()?.min(LONGEST as u32) as i32;
                        if last.0.abs().max(last.1.abs()) > wire::FAR { return None; }
                        rows.push((last.1, last.0..last.0 + long));
                    }
                    if !extent(&rows).is_none_or(fits) { return None; }
                    What::Pour { rows: rows.into(), ink, over: over == 2 }
                }
                _ => return None,
            };
            thing.marks.push(Mark { base, what });
        }
        (fits(thing.from) && fits(thing.to) && thing.marks.len() < usize::from(Slot::MAX - MARKS)).then_some(thing)
    }
}
