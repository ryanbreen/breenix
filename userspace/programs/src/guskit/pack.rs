//! A drawing as bytes: what a session sends to somebody who joins, and what a file has of it, the paper and the things in
//! parts of their own (`super::super::gus`). Numbers are as in a message (`libcollab::wire`), places are those on the
//! drawing, also below 0, and nothing in it goes by the size of a picture.
//!
//! | what | how |
//! | --- | --- |
//! | a corner, which a file has not | (0, 0) |
//! | the paper's paint | its texture and its color |
//! | the pieces of the paper on which something else is | how many, and for each its place in 64ths, and runs of pixels, each as 8 times its length and its kind: 0 the paper's paint, 2 one color, 3 a material with its color and the anchor of its pattern, and 4 a color for each, or 5 for a piece that is all one paint, with that and its anchor |
//! | the things, the lowest first | how many, and for each its form with its points, its letters, or its picture's size and pieces, its paints with how far it had moved when it got each, its box and how far it moved, and its marks |
//!
//! A PNG of before had these beside its picture. Their corner is where the picture's first pixel lies on the drawing, and
//! runs of kind 1 look as the picture shows them. The oldest have no paint for the paper, which was white (`FIRST`).
use super::*;
use super::super::canvas::BARE;
use libcollab::wire::{put_area, put_count, put_int, put_paint, put_points, Reader};

const PIXELS: usize = (TILE * TILE) as usize;
/// What a piece that is all one paint begins with.
const ALL_ONE: u32 = (PIXELS as u32) << 3 | 5;
/// The layouts: without a paint for the paper, and with one.
pub const FIRST: u8 = 1;
pub const LAYOUT: u8 = 2;
/// The most pixels of a picture from elsewhere.
const LARGEST: i64 = 1 << 24;
/// A picture that shows some of the drawing: where it lies there, and its RGB pixels.
#[derive(Clone, Copy)]
struct Shown<'a> { area: Area, rgb: &'a [u8] }

fn put_place((x, y): Point, b: &mut Vec<u8>) { put_int(x, b); put_int(y, b); }
fn put_ink(ink: &Ink, b: &mut Vec<u8>) { put_paint(ink.paint.into(), b); put_place(ink.since, b); }

/// A drawing that is put together from the parts of a file, of which some can be missing.
pub struct Gathered {
    scene: Scene,
    /// How many pixels with a color for each it can still have.
    pub room: i64,
}
impl Gathered {
    pub fn new(room: i64) -> Self { Self { scene: Scene::default(), room } }
    /// Take what `Drawing::paper_to_bytes` gave; `None` for bytes that are no paper, or for one without room.
    pub fn paper(&mut self, bytes: &[u8]) -> Option<()> {
        let mut r = Reader::new(bytes);
        self.scene.take_paper(LAYOUT, &mut r, None, &mut self.room)?;
        r.is_done().then_some(())
    }
    /// The same for the next of `Drawing::things_to_bytes`.
    pub fn things(&mut self, bytes: &[u8]) -> Option<()> {
        let mut r = Reader::new(bytes);
        self.scene.take_things(&mut r, None, &mut self.room)?;
        r.is_done().then_some(())
    }
    pub fn count(&self) -> usize { self.scene.count }
    pub fn drawing(self) -> Drawing { Drawing { scene: self.scene, ..Drawing::default() } }
}
impl Scene {
    fn take_paper(&mut self, layout: u8, r: &mut Reader<'_>, shown: Option<Shown<'_>>, room: &mut i64) -> Option<()> {
        match layout { FIRST => {} LAYOUT => self.base = r.paint().ok()?.into(), _ => return None }
        let mut paper = BTreeMap::new();
        for _ in 0..r.count().ok()? {
            let at = r.point().ok()?;
            // A place that a pixel of the drawing can have.
            if at.0.abs().max(at.1.abs()) > wire::FAR / TILE { return None; }
            let mut one = r.clone();
            let piece = if one.count().ok()? == ALL_ONE { *r = one; Piece::One(r.paint().ok()?.into(), r.point().ok()?) } else { spend(room, PIXELS as i64)?; Piece::Each(tile(r, at, shown)?) };
            paper.insert(at, Arc::new(piece));
        }
        paper.retain(|_, piece: &mut Arc<Piece>| !piece.is_bare());
        self.paper = Arc::new(paper.into());
        Some(())
    }
    /// The next things over those that are here.
    fn take_things(&mut self, r: &mut Reader<'_>, shown: Option<Shown<'_>>, room: &mut i64) -> Option<()> {
        for _ in 0..r.count().ok()? {
            self.last += 1;
            self.push(Id { peer: BEFORE, local: self.last }, Thing::take(r, shown, room)?);
            // `press` leaves no drawing with more, and each side of a session has to have the same things.
            if self.count > MOST || self.weight > ROOM && self.count > 1 { *room = -1; return None; }
        }
        Some(())
    }
}
/// Take pixels from what there is room for.
fn spend(room: &mut i64, pixels: i64) -> Option<()> { *room -= pixels; (*room >= 0).then_some(()) }

impl Drawing {
    /// All of it.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut b = Vec::new();
        put_place((0, 0), &mut b);
        b.extend_from_slice(&self.paper_to_bytes());
        put_count(self.scene.count as u32, &mut b);
        for (_, _, thing) in self.scene.chunks.iter().flat_map(|chunk| &chunk.things) { thing.put(&mut b); }
        b
    }
    /// The paper alone: its paint, and its pieces.
    pub fn paper_to_bytes(&self) -> Vec<u8> {
        let mut b = Vec::new();
        put_paint(self.scene.base.into(), &mut b);
        put_count(self.scene.paper.len() as u32, &mut b);
        for (at, piece) in self.scene.paper.iter() {
            put_place(*at, &mut b);
            match &**piece {
                Piece::One(paint, anchor) => { put_count(ALL_ONE, &mut b); put_paint((*paint).into(), &mut b); put_place(*anchor, &mut b); }
                Piece::Each(tile) => put_tile(tile, &mut b),
            }
        }
        b
    }
    /// The things alone, the lowest first, some at a time: each time how many, and they themselves, with one that brings
    /// the bytes to `large` as the last.
    pub fn things_to_bytes(&self, large: usize) -> impl Iterator<Item = Vec<u8>> + '_ {
        let mut things = self.scene.chunks.iter().flat_map(|chunk| &chunk.things);
        std::iter::from_fn(move || {
            let (mut count, mut b) = (0, Vec::new());
            while b.len() < large { let Some((_, _, thing)) = things.next() else { break }; thing.put(&mut b); count += 1; }
            let mut all = Vec::with_capacity(b.len() + 4);
            put_count(count, &mut all);
            all.append(&mut b);
            (count > 0).then_some(all)
        })
    }
    pub fn count(&self) -> usize { self.scene.count }
    /// How many of its pixels have a color for each in memory: those of its pictures, and of the paper on which something
    /// is.
    pub fn pixels(&self) -> i64 {
        let paper = self.scene.paper.values().filter(|piece| matches!(***piece, Piece::Each(_))).count() * PIXELS;
        let pictures = self.scene.chunks.iter().flat_map(|chunk| &chunk.things).filter_map(|(_, _, thing)| match &thing.form { Form::Picture(image) => Some(image.size()), _ => None });
        paper as i64 + pictures.map(|(w, h)| i64::from(w) * i64::from(h)).sum::<i64>()
    }
    /// The SHA-256 of all of it: the paper and each thing, in their order, also where another hides it. The numbers of
    /// the things are not in it, for a new session changes those alone.
    pub fn state(&self) -> [u8; 32] {
        *self.state.get_or_init(|| {
            let mut b = Vec::new();
            put_paint(self.scene.base.into(), &mut b);
            // Each part keeps its own: a stroke over a photo takes the photo's no second time.
            let paper = &self.scene.paper;
            b.extend_from_slice(paper.digest.get_or_init(|| {
                let mut b = Vec::new();
                for (at, piece) in paper.iter() { put_place(*at, &mut b); b.extend_from_slice(&piece.digest()); }
                libpixcheck::sha256(&b)
            }));
            for (_, _, thing) in self.scene.chunks.iter().flat_map(|chunk| &chunk.things) { b.extend_from_slice(thing.digest()); }
            libpixcheck::sha256(&b)
        })
    }
    /// The drawing that `to_bytes` gave, in that layout; `None` for bytes that are none. `shown` are the width, the
    /// height, and the pixels of the picture that they went with in a PNG of before. Gives where that lies, too.
    pub fn from_bytes(layout: u8, bytes: &[u8], shown: Option<(Point, &[u8])>) -> Option<(Self, Point)> {
        let mut r = Reader::new(bytes);
        let corner = r.point().ok()?;
        let shown = match shown { Some(((w, h), rgb)) => Some(Shown { area: Area::new(corner.0, corner.1, w, h), rgb }).filter(|_| rgb.len() as i64 == 3 * i64::from(w) * i64::from(h)), None => None };
        let mut all = Gathered::new(i64::MAX);
        all.scene.take_paper(layout, &mut r, shown, &mut all.room)?;
        all.scene.take_things(&mut r, shown, &mut all.room)?;
        if !r.is_done() { return None; }
        Some((all.drawing(), corner))
    }
    /// What a picture of before shows as the paper itself, white where nothing was.
    pub fn on_paper(picture: &Canvas) -> Self {
        let (w, h) = picture.dimensions();
        let mut drawing = Self::default();
        let mut rows: BTreeMap<Point, Vec<Row>> = BTreeMap::new();
        picture.each_run(None, |run| {
            if run.material == 0 && run.color == [255; 3] { return; }
            let (y, x) = (run.y as i32, run.x as i32..(run.x + run.width) as i32);
            for i in x.start / TILE..=(x.end - 1) / TILE { rows.entry((i, y / TILE)).or_default().push((y, x.start.max(i * TILE)..x.end.min((i + 1) * TILE))); }
        });
        let pieces = rows.into_iter().map(|(at, rows)| {
            let mut tile = Canvas::bare(TILE as usize, TILE as usize);
            let corner = (at.0 * TILE, at.1 * TILE);
            for (y, x) in rows { tile.copy(picture, (-corner.0, -corner.1), &(x.start - corner.0..x.end.min(w as i32) - corner.0, y - corner.1..(y + 1).min(h as i32) - corner.1)); }
            (at, Arc::new(Piece::Each(tile)))
        }).collect::<BTreeMap<_, _>>();
        drawing.scene.paper = Arc::new(pieces.into());
        drawing
    }
}
/// The runs of a piece, by what each is.
fn put_tile(tile: &Canvas, b: &mut Vec<u8>) {
    #[derive(PartialEq)]
    enum Kind { Bare, One([u8; 3]), Moves([u8; 3], u8, Point) }
    let mut kinds: Vec<(Kind, usize)> = Vec::new();
    tile.each_run(None, |run| {
        let kind = if run.material == BARE { Kind::Bare } else if run.material != 0 { Kind::Moves(run.color, run.material, run.anchor) } else { Kind::One(run.color) };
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
            Kind::Bare => head(0, b),
            Kind::One(color) => { head(2, b); b.extend_from_slice(color); }
            Kind::Moves(color, material, anchor) => { head(3, b); b.push(*material); b.extend_from_slice(color); put_place(*anchor, b); }
        }
        i += 1;
    }
}
fn tile(r: &mut Reader<'_>, (i, j): Point, shown: Option<Shown<'_>>) -> Option<Canvas> {
    let mut tile = Canvas::bare(TILE as usize, TILE as usize);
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
                let (at, Shown { area, rgb }) = ((i * TILE + x, j * TILE + y), shown?);
                if !area.has(at) { return None; }
                let from = ((at.1 - area.y) as usize * area.w as usize + (at.0 - area.x) as usize) * 3;
                rgb.get(from..from + 3)?.try_into().ok()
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
    fn digest(&self) -> &[u8; 32] {
        self.digest.get_or_init(|| {
            let mut b = Vec::new();
            if let Form::Picture(image) = &self.form {
                // It keeps its own, however often it is moved, drawn on, and erased.
                b.push(8);
                put_place(image.size(), &mut b);
                b.extend_from_slice(&image.pixels().digest());
            } else { self.put_form(&mut b); }
            self.put_rest(&mut b);
            libpixcheck::sha256(&b)
        })
    }
    fn put(&self, b: &mut Vec<u8>) {
        self.put_form(b);
        self.put_rest(b);
    }
    fn put_form(&self, b: &mut Vec<u8>) {
        match &self.form {
            Form::Picture(image) => {
                b.push(8);
                let (w, h) = image.size();
                put_place((w, h), b);
                each_piece(w, h, |at| {
                    let mut tile = Canvas::bare(TILE as usize, TILE as usize);
                    tile.copy(image.pixels(), (-at.0 * TILE, -at.1 * TILE), &(0..TILE, 0..TILE));
                    put_tile(&tile, b);
                    Some(())
                });
            }
            Form::Stroke(points) => { b.push(0); put_points(points, b); }
            Form::Shape(tool, points) => { b.push(*tool); put_points(points, b); }
            Form::Letters(parts) => {
                b.push(7);
                put_count(parts.len() as u32, b);
                for part in parts.iter() { put_area(part.area, b); put_count(part.bytes.len() as u32, b); b.extend_from_slice(&part.bytes); }
            }
        }
    }
    fn put_rest(&self, b: &mut Vec<u8>) {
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
    fn take(r: &mut Reader<'_>, shown: Option<Shown<'_>>, room: &mut i64) -> Option<Self> {
        let points = |r: &mut Reader<'_>| Some(Arc::<[Point]>::from(r.points(usize::MAX).ok().filter(|points| !points.is_empty())?));
        let form = match r.u8().ok()? {
            8 => {
                let (w, h) = r.point().ok()?;
                if w < 1 || h < 1 || i64::from(w) * i64::from(h) > LARGEST { return None; }
                spend(room, i64::from(w) * i64::from(h))?;
                return Self::take_picture(r, (w, h), shown);
            }
            0 => Form::Stroke(points(r)?),
            tool @ (2..=4 | 9) => Form::Shape(tool, points(r).filter(|points| if tool == 9 { points.len() > 1 } else { points.len() == 2 })?),
            7 => {
                let mut parts = Vec::new();
                for _ in 0..r.count().ok()? {
                    let area = r.area().ok()?;
                    let n = r.count().ok()? as usize;
                    let bytes = r.take(n).ok()?;
                    if !libcollab::coverage::fits(bytes, u16::try_from(area.w).ok()?, u16::try_from(area.h).ok()?) { return None; }
                    parts.push(written::Part::new(area, bytes.into()));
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
        thing.take_rest(r)
    }
    /// A picture's pieces, and what every thing ends with. Its pieces can be what the drawing's picture shows, whose
    /// place on it only the box says that comes after them.
    fn take_picture(r: &mut Reader<'_>, (w, h): Point, shown: Option<Shown<'_>>) -> Option<Self> {
        let start = r.clone();
        let skip = |r: &mut Reader<'_>| each_piece(w, h, |_| skip_tile(r));
        skip(r)?;
        let [width, has] = r.array().ok()?;
        if (width, has) != (1, 0) { return None; }
        let to = r.clone().area().ok()?;
        let mut pixels = Canvas::new(w as usize, h as usize);
        let shown = shown.map(|shown| Shown { area: shown.area.moved((-to.x, -to.y)), ..shown });
        let mut from = start;
        each_piece(w, h, |at| { pixels.copy(&tile(&mut from, at, shown)?, (at.0 * TILE, at.1 * TILE), &(0..w, 0..h)); Some(()) })?;
        Self::picture(pixels.into(), to)?.take_rest(r)
    }
    fn take_rest(mut self, r: &mut Reader<'_>) -> Option<Self> {
        let points = |r: &mut Reader<'_>| Some(Arc::<[Point]>::from(r.points(usize::MAX).ok().filter(|points| !points.is_empty())?));
        let ink = |r: &mut Reader<'_>| Some(Ink { paint: r.paint().ok()?.into(), since: r.point().ok()? });
        let thing = &mut self;
        (thing.to, thing.shift) = (r.area().ok()?, r.point().ok()?);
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
                        let long = r.count().ok()?.min(wire::FAR as u32) as i32;
                        if last.0.abs().max(last.1.abs()) > wire::FAR { return None; }
                        rows.push((last.1, last.0..last.0 + long));
                    }
                    if !extent(&rows).is_none_or(fits) || !rows.is_sorted_by_key(|(y, x)| (*y, x.start)) { return None; }
                    What::Pour { rows: rows.into(), ink, over: over == 2 }
                }
                _ => return None,
            };
            thing.marks.push(Mark { base, what });
        }
        (fits(self.to) && self.marks.len() < usize::from(Slot::MAX - MARKS)).then_some(self)
    }
}
/// The pieces of a picture of that size, in their order.
fn each_piece(w: i32, h: i32, mut to: impl FnMut(Point) -> Option<()>) -> Option<()> {
    for j in 0..(h + TILE - 1) / TILE { for i in 0..(w + TILE - 1) / TILE { to((i, j))?; } }
    Some(())
}
/// Pass over a piece.
fn skip_tile(r: &mut Reader<'_>) -> Option<()> {
    let mut next = 0;
    while next < PIXELS {
        let head = r.count().ok()?;
        let (n, kind) = ((head >> 3) as usize, head & 7);
        if n == 0 || n > PIXELS - next { return None; }
        next += n;
        match kind { 0 | 1 => {} 2 => { r.take(3).ok()?; } 3 => { r.take(4).ok()?; r.point().ok()?; } 4 => { r.take(3 * n).ok()?; } _ => return None }
    }
    Some(())
}
