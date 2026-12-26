//! What a fill does to a drawing. The region round the pressed pixel is the one that shows (`Sea`), however far it goes
//! beyond a window. One that has no end is the paper itself, which gets the paint everywhere (`Scene::base`), and what
//! somebody drew keeps its own. Each part of any other belongs to what shows there:
//!
//! - The line or the inside of a thing gets the new paint, all of it when all that shows of it was in the region, and
//!   otherwise a mark for that part.
//! - The paper inside a thing that goes round it alone, as a circle does or a loop of the pen, becomes that thing's
//!   inside, so that it goes along.
//! - All other paper is poured itself.
//!
//! What lies hidden under other things gets what is nearest to it, so that taking those away leaves no hole. A shape
//! whose inside is bare while a part of the paper round it is poured keeps a bare inside of its own, and the pour goes on
//! under it.
use super::*;
use super::super::canvas::{textures, BARE};
use std::collections::{BTreeSet, BinaryHeap, VecDeque};

/// The side of the pieces in which a region is looked for, and the most of them.
const SIDE: i32 = 128;
const MOST: usize = 1 << 17;
const IS: u8 = 1;
/// A speck that a grain leaves bare, which is no edge.
const LEAVES: u8 = 2;
const SEEN: u8 = 4;
/// The region of one paint round a place: a wall of bricks is one region, whichever of its shades was pressed, and what
/// moves is not one with a plain area of its color.
struct Sea<'a> {
    scene: &'a Scene,
    /// The paint with its anchor, and the material.
    now: Paint,
    kind: u8,
    anchor: Point,
    /// Whether bare paper is of it.
    open: bool,
    /// For each piece what its pixels are, or `None` for bare paper that is all of it.
    pieces: BTreeMap<Point, Option<Vec<u8>>>,
}
impl Sea<'_> {
    /// Look at a piece for the first time.
    fn piece(&mut self, at: Point) {
        if self.pieces.contains_key(&at) { return; }
        let area = Area::new(at.0 * SIDE, at.1 * SIDE, SIDE, SIDE);
        let window = within(area);
        if self.open && self.scene.pieces(area).next().is_none() && self.scene.each(area).all(|(_, (.., thing))| thing.layers(&window).is_empty()) {
            self.pieces.insert(at, None);
            return;
        }
        let mut canvas = Canvas::new(SIDE as usize, SIDE as usize);
        self.scene.paint(&mut canvas, (area.x, area.y), area, TRUE_SIZE);
        let cells = (0..(SIDE * SIDE) as usize).map(|i| {
            let (x, y) = (i as i32 % SIDE + area.x - self.anchor.0, i as i32 / SIDE + area.y - self.anchor.1);
            let is = canvas.cell(i).0 == self.kind && canvas.pixels()[i * 3..i * 3 + 3] == self.now.fill(x, y);
            if is { IS } else if self.now.leaves(x, y) { LEAVES } else { 0 }
        }).collect();
        self.pieces.insert(at, Some(cells));
    }
    /// Go everywhere from a place. Returns whether the region has an end; `None` if it is too large to tell.
    fn fill(&mut self, at: Point, content: Area) -> Option<bool> {
        // How far a piece is from where nothing is drawn: the nearest first, for an open region to be found at once.
        let out = |(i, j): Point| {
            let far = |at: i32, from: i32, size: i32| (at * SIDE + SIDE - from).min(from + size - at * SIDE);
            far(i, content.x, content.w).min(far(j, content.y, content.h))
        };
        let of = |p: Point| (p.0.div_euclid(SIDE), p.1.div_euclid(SIDE));
        let mut starts: BTreeMap<Point, Vec<usize>> = BTreeMap::from([(of(at), vec![(at.1.rem_euclid(SIDE) * SIDE + at.0.rem_euclid(SIDE)) as usize])]);
        let mut next = BinaryHeap::from([(std::cmp::Reverse(out(of(at))), of(at))]);
        let mut whole = BTreeSet::new();
        while let Some((_, here)) = next.pop() {
            let Some(mut stack) = starts.remove(&here) else { continue };
            // A paint can lie between the bricks of the paper as if it went on there. Out there it has no edge either.
            if !self.open && out(here) <= 0 { return Some(false); }
            self.piece(here);
            if self.pieces.len() > MOST { return None; }
            let side = SIDE as usize;
            let mut to = |from: Point, cell: usize| {
                let new = starts.entry(from).or_default();
                if new.is_empty() { next.push((std::cmp::Reverse(out(from)), from)); }
                new.push(cell);
            };
            let Some(cells) = self.pieces.get_mut(&here).and_then(Option::as_mut) else {
                if out(here) <= 0 { return Some(false); }
                if !whole.insert(here) { continue; }
                for i in 0..side {
                    to((here.0 - 1, here.1), i * side + side - 1);
                    to((here.0 + 1, here.1), i * side);
                    to((here.0, here.1 - 1), (side - 1) * side + i);
                    to((here.0, here.1 + 1), i);
                }
                continue;
            };
            while let Some(i) = stack.pop() {
                if cells[i] & SEEN != 0 || cells[i] & (IS | LEAVES) == 0 { continue; }
                cells[i] |= SEEN;
                let (x, y) = (i % side, i / side);
                if x > 0 { stack.push(i - 1); } else { to((here.0 - 1, here.1), i + side - 1); }
                if x + 1 < side { stack.push(i + 1); } else { to((here.0 + 1, here.1), i + 1 - side); }
                if y > 0 { stack.push(i - side); } else { to((here.0, here.1 - 1), i + side * (side - 1)); }
                if y + 1 < side { stack.push(i + side); } else { to((here.0, here.1 + 1), i - side * (side - 1)); }
            }
        }
        // A speck goes with the crayon all round it. No two of them lie side by side.
        self.pieces.retain(|at, cells| match cells { None => whole.contains(at), Some(cells) => cells.iter().any(|c| c & SEEN != 0) });
        let specks: Vec<Point> = self.pieces.iter().flat_map(|(at, cells)| cells.iter().flatten().enumerate().filter(|(_, c)| **c & (LEAVES | SEEN) == LEAVES | SEEN).map(|(i, _)| (at.0 * SIDE + i as i32 % SIDE, at.1 * SIDE + i as i32 / SIDE))).collect();
        for (x, y) in specks {
            let inside = |x: i32, y: i32| self.pieces.get(&of((x, y))).is_some_and(|cells| cells.as_ref().is_none_or(|cells| cells[(y.rem_euclid(SIDE) * SIDE + x.rem_euclid(SIDE)) as usize] & (IS | SEEN) == IS | SEEN));
            if [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)].into_iter().all(|(x, y)| inside(x, y)) {
                if let Some(Some(cells)) = self.pieces.get_mut(&of((x, y))) { cells[(y.rem_euclid(SIDE) * SIDE + x.rem_euclid(SIDE)) as usize] |= IS; }
            }
        }
        Some(true)
    }
    /// The rows of it, in order.
    fn rows(&self) -> Vec<Row> {
        shape::joined(self.pieces.iter().flat_map(|(at, cells)| {
            let area = Area::new(at.0 * SIDE, at.1 * SIDE, SIDE, SIDE);
            cells.as_ref().map_or_else(|| all_rows(area), |cells| rows_of(area, |i| cells[i] & (IS | SEEN) == IS | SEEN))
        }).collect())
    }
}
fn many(rows: &[Row]) -> i64 { rows.iter().map(|(_, x)| i64::from(x.end - x.start)).sum() }

/// What of an area a thing goes round: the cells that are neither its line nor reached from outside.
fn enclosed(cells: &Cells) -> Vec<bool> {
    let grid = &cells.top;
    let (w, n) = (grid.area.w as usize, grid.cells.len());
    // Its line keeps one pixel's distance from the edge of the area, unless it is a text.
    let mut outside = vec![false; n];
    let mut next: Vec<usize> = (0..n).filter(|i| (i % w == 0 || i % w == w - 1 || *i < w || *i >= n - w) && !cells.solid[*i]).collect();
    for &i in &next { outside[i] = true; }
    while let Some(i) = next.pop() {
        for j in grid.beside(i) { if !cells.solid[j] && !std::mem::replace(&mut outside[j], true) { next.push(j); } }
    }
    outside.iter().zip(&cells.solid).map(|(out, line)| !out && !line).collect()
}
/// Whom a cell that nobody sees belongs to.
#[derive(Clone, Copy, PartialEq)]
enum Cell { Poured, Other, Hidden, Out }
/// Give each hidden cell to what is nearest to it, through hidden cells.
fn share<T: Copy>(grid: &Grid<T>, cells: &mut [Cell]) {
    let mut next: VecDeque<usize> = [Cell::Poured, Cell::Other].into_iter().flat_map(|of| cells.iter().enumerate().filter(move |(_, c)| **c == of).map(|(i, _)| i)).collect();
    while let Some(i) = next.pop_front() {
        for j in grid.beside(i) { if cells[j] == Cell::Hidden { cells[j] = cells[i]; next.push_back(j); } }
    }
}

impl Drawing {
    /// Fill the region of one paint round a place.
    pub(super) fn pour(&mut self, at: Point, paint: Paint) {
        let one = Area::new(at.0, at.1, 1, 1);
        // The thing that shows there, and its paint.
        let owner = self.scene.each(one).rev().find_map(|(spot, (_, _, thing))| match thing.layers(&within(one)).pop()? {
            Layer::Rows { paint, anchor, .. } => Some((spot, Some((paint, anchor)))),
            Layer::Levels { paint, anchor, levels, .. } => Some((spot, (levels[0] == coverage::FULL).then_some((paint, anchor)))),
            Layer::Colors { .. } => Some((spot, None)),
        });
        let owner = owner.and_then(|(spot, ink)| Some((spot, ink?)));
        let (seen, anchor) = match owner {
            Some((_, (now, anchor))) if now.material() == 0 => ((now, 0), anchor),
            _ => {
                let round = one.wider(textures::NEAR);
                let bare = self.scene.each(one).all(|(_, (.., thing))| thing.layers(&within(one)).is_empty())
                    && self.scene.pieces(one).all(|((i, j), piece)| piece.cell(((at.1 - j * TILE) * TILE + at.0 - i * TILE) as usize).0 == BARE);
                (if bare { self.scene.base.seen() } else { self.part(round).seen((round.x, round.y), at) }, (0, 0))
            }
        };
        if Canvas::is_filled(paint, seen) { return; }
        let base = self.scene.base;
        let open = seen == base.seen() && (anchor == (0, 0) || base.solid().is_some());
        let mut sea = Sea { scene: &self.scene, now: seen.0, kind: seen.1, anchor, pieces: BTreeMap::new(), open };
        let content = self.scene.content();
        let Some(ends) = sea.fill(at, content) else { return };
        if !ends {
            match owner {
                // Something as white as the paper that it lies on: that alone was meant.
                Some((spot, _)) => {
                    let thing = &self.scene.chunks[spot.0].things[spot.1].2;
                    let Some(rows) = thing.strips(false).flat_map(|strip| thing.layers(&within(strip))).filter(|layer| layer.meets(&[(at.1, at.0..at.0 + 1)])).last().map(|layer| layer.painted()) else { return };
                    self.pour_large(Some(spot), &rows, paint);
                }
                None if open => self.scene.base = paint,
                None => {}
            }
            return;
        }
        let region = sea.rows();
        let Some(area) = extent(&region) else { return };
        if pixels(area) > EXACT { return self.pour_large(owner.map(|o| o.0), &region, paint); }
        // A little more than the region, for what lies hidden beside it.
        let stage = area.wider(4);
        let canvas = self.part(stage);
        let color = |p: Point| canvas.color((p.0 - stage.x) as usize, (p.1 - stage.y) as usize);
        // Whose each pixel is: the number of the owner less one, 0 for the paper.
        let mut whose = Grid::new(area, 0u32);
        let mut left = Grid::new(area, false);
        left.set(&region, true);
        let filled = Grid { area, cells: left.cells.clone() };
        let filled = |p: Point| filled.get(p) == Some(true);
        let mut rest = left.cells.iter().filter(|l| **l).count();
        let mut owners: Vec<Spot> = Vec::new();
        if let Some((spot, _)) = owner {
            // The specks that a grain leaves bare are its own, whatever shows through.
            owners.push(spot);
            if seen.0.leaves_specks() {
                for i in 0..left.cells.len() {
                    let p = left.place(i);
                    if left.cells[i] && color(p) != seen.0.fill(p.0 - anchor.0, p.1 - anchor.1) { (left.cells[i], whose.cells[i]) = (false, 1); rest -= 1; }
                }
            }
        }
        for (spot, (_, _, thing)) in self.scene.each(area).rev() {
            if rest == 0 { break; }
            if !thing.can_show(seen) { continue; }
            let number = owners.iter().position(|o| *o == spot).unwrap_or(owners.len()) as u32 + 1;
            let mut any = false;
            for layer in thing.layers(&within(area)).iter().rev() {
                each_part(area, &layer.painted(), |part| for i in part { if left.cells[i] { (left.cells[i], whose.cells[i], any) = (false, number, true); rest -= 1; } });
            }
            if number as usize > owners.len() && any { owners.push(spot); }
        }
        // The numbers count from the topmost thing down, and no change here moves one.
        for (n, &spot) in owners.iter().enumerate() {
            let thing = self.scene.chunks[spot.0].things[spot.1].2.clone();
            let mine = |p: Point| whose.get(p) == Some(n as u32 + 1) && filled(p);
            if pixels(thing.bounds()) > EXACT {
                let rows = whose.rows(|i| whose.cells[i] == n as u32 + 1);
                self.pour_large(Some(spot), &rows, paint);
                continue;
            }
            let new = thing.poured(paint, &self.covered(spot, thing.bounds()), mine);
            self.scene.set(spot, new);
        }
        let open: Vec<Row> = whose.rows(|i| whose.cells[i] == 0 && filled(whose.place(i)));
        if let Some(part) = extent(&open) {
            match self.round(&open, part) {
                Some((spot, cells)) => { self.pour_inside(spot, &cells, &open, Ink { paint, since: self.scene.chunks[spot.0].things[spot.1].2.shift }, false); }
                None => self.pour_paper(&open, &canvas, stage, seen, anchor, paint),
            }
        }
    }
    /// Fill rows that are too many, or on something too large, to go by each pixel of it: what shows there, `owner`, or
    /// the inside of the smallest shape that goes round them all, gets the paint wholly if that is nearly all of it, and
    /// otherwise a mark.
    fn pour_large(&mut self, owner: Option<Spot>, rows: &[Row], paint: Paint) {
        let Some(part) = extent(rows) else { return };
        let (Some(first), count) = (rows.first(), many(rows)) else { return };
        let ink = |thing: &Thing| Ink { paint, since: thing.shift };
        if let Some(spot) = owner {
            let thing = self.scene.chunks[spot.0].things[spot.1].2.clone();
            let one = (first.1.start, first.0..first.0 + 1);
            let slots = [(INSIDE, thing.inside), (LINE, thing.line)].into_iter().filter(|_| thing.marks.is_empty()).filter_map(|(slot, of)| Some((slot, thing.rows(of?, slot, &within(thing.bounds())))));
            let slot = slots.filter(|(_, rows)| rows.iter().any(|(y, x)| (*y, one.0) == (first.0, first.1.start) && x.contains(&one.0) || *y == first.0 && x.contains(&first.1.start))).last();
            let mut new = thing.as_ref().clone().renewed();
            match slot {
                Some((INSIDE, all)) if count * 10 >= many(&all) * 9 => new.inside = Some(ink(&thing)),
                Some((LINE, all)) if count * 10 >= many(&all) * 9 => (new.line, new.whole) = (Some(ink(&thing)), true),
                slot => new.marks.push(Mark { base: thing.to, what: What::Pour { rows: rows.into(), ink: ink(&thing), over: !matches!(slot, Some((INSIDE, _))) } }),
            }
            return self.scene.set(spot, new);
        }
        let mut round: Vec<_> = self.scene.each(part).filter(|(_, (_, area, thing))| thing.is_closed() && area.shared(part) == part).map(|(spot, (_, area, thing))| (pixels(*area), spot, thing.clone())).collect();
        round.sort_by_key(|(size, spot, _)| (*size, std::cmp::Reverse(*spot)));
        for (_, spot, thing) in round {
            let Some(path) = thing.path((0, 0)) else { continue };
            let inside = path.inside(&within(part));
            // Both are in order, and one row of a shape can have several parts.
            let mut from = 0;
            let all = rows.iter().all(|(y, x)| {
                while inside.get(from).is_some_and(|(row, _)| row < y) { from += 1; }
                inside[from..].iter().take_while(|(row, _)| row == y).any(|(_, of)| of.start <= x.start && of.end >= x.end)
            });
            if !all { continue; }
            let mut new = thing.as_ref().clone().renewed();
            if thing.inside.is_none() && thing.marks.is_empty() && count * 10 >= many(&path.inside(&within(thing.bounds()))) * 9 { new.inside = Some(ink(&thing)); }
            else { new.marks.push(Mark { base: thing.to, what: What::Pour { rows: rows.into(), ink: ink(&thing), over: false } }); }
            return self.scene.set(spot, new);
        }
        self.scene.paper(rows, paint);
    }
    /// The cells of an area that things above one cover.
    fn covered(&self, spot: Spot, area: Area) -> Grid<bool> {
        let mut grid = Grid::new(area, false);
        for (_, (_, _, thing)) in self.scene.each(area).filter(|(s, _)| *s > spot) { thing.mark_on(&mut grid, &within(area)); }
        grid
    }
    /// The smallest thing that goes round all of these rows by itself.
    fn round(&self, rows: &[Row], part: Area) -> Option<(Spot, Cells)> {
        let around = part.wider(1);
        let mut found: Vec<_> = self.scene.each(part).filter(|(_, (_, area, thing))| area.shared(around) == around && !thing.is_dot() && pixels(*area) <= EXACT)
            .map(|(spot, (_, area, thing))| (pixels(*area), spot, thing)).collect();
        found.sort_by_key(|(size, spot, _)| (*size, std::cmp::Reverse(*spot)));
        found.into_iter().find_map(|(_, spot, thing)| {
            let cells = thing.cells(thing.bounds());
            let inside = enclosed(&cells);
            let mut all = true;
            cells.top.each(rows, |part| all &= inside[part].iter().all(|i| *i));
            all.then_some((spot, cells))
        })
    }
    /// Pour rows of the paper inside a thing, whose cells are given, with what the thing hides of the same part. With
    /// `bare` it is what the inside shows already. Returns whether it did.
    fn pour_inside(&mut self, spot: Spot, cells: &Cells, rows: &[Row], ink: Ink, bare: bool) -> bool {
        let grid = &cells.top;
        // The parts of the inside that the rows are in.
        let inside = enclosed(cells);
        let mut here = vec![false; inside.len()];
        let mut next = Vec::new();
        grid.each(rows, |part| for i in part { if inside[i] { here[i] = true; next.push(i); } });
        while let Some(i) = next.pop() { for j in grid.beside(i) { if inside[j] && !std::mem::replace(&mut here[j], true) { next.push(j); } } }
        // An older thing that shows there would show through the pour as a hole in it, so this one goes below it if
        // their lines do not cross.
        let there = grid.rows(|i| here[i]);
        let mut place = spot;
        let older = self.scene.each(grid.area).find(|(s, (_, _, thing))| *s < spot && thing.layers(&within(grid.area)).iter().any(|layer| layer.meets(&there))).map(|(s, _)| s);
        if let Some(older) = older {
            let line = grid.rows(|i| cells.solid[i]);
            let crosses = self.scene.each(grid.area).any(|(s, (_, _, thing))| s >= older && s < spot && thing.layers(&within(grid.area)).iter().any(|layer| layer.meets(&line)));
            if crosses && bare { return false; }
            if !crosses { self.scene.lower(spot, older); place = older; }
        }
        let covered = self.covered(place, grid.area);
        let mut state = vec![Cell::Out; here.len()];
        for (i, cell) in state.iter_mut().enumerate().filter(|(i, _)| here[*i]) { *cell = if covered.cells[i] { Cell::Hidden } else { Cell::Other }; }
        grid.each(rows, |part| for i in part { if here[i] { state[i] = Cell::Poured; } });
        let thing = &self.scene.chunks[place.0].things[place.1].2;
        let whole = here == inside && !state.contains(&Cell::Other);
        let cut = thing.marks.iter().any(|mark| matches!(mark.what, What::Cut { .. } | What::Pour { over: false, .. }));
        let new = if whole && !cut && thing.inside.is_none() && matches!(thing.form, Form::Shape(3 | 4 | 9, _)) {
            Thing { inside: Some(ink), ..(**thing).clone() }.renewed()
        } else {
            share(grid, &mut state);
            // It goes on to the middle of the line round it, which stays as wide when the thing grows.
            let mut edge: Vec<usize> = (0..state.len()).filter(|i| state[*i] == Cell::Poured).collect();
            for _ in 0..thing.reach() {
                let mut next = Vec::new();
                // Each cell once, though several of the last ones lie beside it.
                for &i in &edge { for j in grid.beside(i) { if cells.solid[j] && std::mem::replace(&mut state[j], Cell::Poured) != Cell::Poured { next.push(j); } } }
                edge = next;
            }
            thing.with(Mark { base: thing.to, what: What::Pour { rows: grid.rows(|i| state[i] == Cell::Poured).into(), ink, over: false } })
        };
        self.scene.set(place, new);
        true
    }
    /// Pour rows of the paper that nothing alone goes round, where `seen` was. `canvas` is what `picture`, an area with
    /// all of them, shows.
    fn pour_paper(&mut self, rows: &[Row], canvas: &Canvas, picture: Area, seen: (Paint, u8), anchor: Point, paint: Paint) {
        let mut paper = Canvas::new(picture.w as usize, picture.h as usize);
        paper.paint_rows((picture.x, picture.y), &all_rows(picture), self.scene.base, (0, 0));
        self.scene.paint_pieces(&mut paper, (picture.x, picture.y), picture, 0);
        let same = |a: &Canvas, b: &Canvas, i: usize| { let (x, y) = (i % picture.w as usize, i / picture.w as usize); a.color(x, y) == b.color(x, y) && a.materials().map_or(0, |m| m[i]) == b.materials().map_or(0, |m| m[i]) };
        let mut grid = Grid::new(picture, Cell::Hidden);
        for i in 0..grid.cells.len() { if same(canvas, &paper, i) { grid.cells[i] = Cell::Other; } }
        grid.set(rows, Cell::Poured);
        // Bare paper that the pour goes all the way round.
        let islands = {
            let (w, n) = (picture.w as usize, grid.cells.len());
            let mut out: Vec<bool> = grid.cells.iter().map(|c| *c == Cell::Poured).collect();
            let mut next: Vec<usize> = (0..n).filter(|i| (i % w == 0 || i % w == w - 1 || *i < w || *i >= n - w) && !out[*i]).collect();
            for &i in &next { out[i] = true; }
            while let Some(i) = next.pop() { for j in grid.beside(i) { if !std::mem::replace(&mut out[j], true) { next.push(j); } } }
            (0..n).filter(|i| !out[*i] && grid.cells[*i] == Cell::Other).map(|i| grid.place(i))
                .filter(|p| seen.1 == 0 && { let (x, y) = ((p.0 - picture.x) as usize, (p.1 - picture.y) as usize); canvas.color(x, y) == seen.0.fill(p.0 - anchor.0, p.1 - anchor.1) }).collect::<Vec<_>>()
        };
        if let Some(part) = Area::round(islands.iter().copied()) {
            let mut bare = Grid::new(part, false);
            for p in islands { if let Some(i) = bare.at(p) { bare.cells[i] = true; } }
            // The largest first, for what lies in it goes with it.
            let mut round: Vec<_> = self.scene.each(part).filter(|(_, (_, area, thing))| area.w > 2 && area.h > 2 && !thing.is_dot() && pixels(*area) <= EXACT).map(|(_, (id, area, _))| (pixels(*area), *id)).collect();
            round.sort_by_key(|(size, id)| (std::cmp::Reverse(*size), *id));
            for (_, id) in round {
                let Some(spot) = self.scene.find(id) else { continue };
                let thing = self.scene.chunks[spot.0].things[spot.1].2.clone();
                let bounds = thing.bounds();
                let some = bounds.shared(part);
                if !(some.y..some.y + some.h).any(|y| (some.x..some.x + some.w).any(|x| bare.get((x, y)) == Some(true))) { continue; }
                let cells = thing.cells(bounds);
                let inside = enclosed(&cells);
                let rows = cells.top.rows(|i| inside[i] && bare.get(cells.top.place(i)) == Some(true));
                let since = (thing.shift.0 - anchor.0, thing.shift.1 - anchor.1);
                if rows.is_empty() || !self.pour_inside(spot, &cells, &rows, Ink { paint: seen.0, since }, true) { continue; }
                bare.set(&rows, false);
                grid.set(&rows, Cell::Hidden);
            }
        }
        let mut cells = std::mem::take(&mut grid.cells);
        // `share` takes a grid for its sides alone.
        grid.cells = vec![Cell::Out; cells.len()];
        share(&grid, &mut cells);
        // The soft edge of a letter shows what is poured under it.
        self.scene.paper(&Grid { area: picture, cells }.rows_of(Cell::Poured), paint);
    }
}
impl Grid<Cell> {
    fn rows_of(&self, cell: Cell) -> Vec<Row> { self.rows(|i| self.cells[i] == cell) }
}
impl Scene {
    /// An area with all that is drawn, and more.
    fn content(&self) -> Area {
        let tiles = self.paper.keys().map(|(i, j)| Area::new(i * TILE, j * TILE, TILE, TILE));
        self.chunks.iter().map(|chunk| chunk.area).chain(tiles).reduce(Area::with).unwrap_or_default()
    }
}
impl Thing {
    /// Whether a pixel of it can look so.
    fn can_show(&self, (now, kind): (Paint, u8)) -> bool {
        if kind == 0 && matches!(self.form, Form::Picture(_)) { return true; }
        let marks = self.marks.iter().filter_map(|mark| match mark.what { What::Pour { ink, .. } => Some(ink), What::Cut { .. } => None });
        [self.line, self.inside, self.edge.map(|e| e.1)].into_iter().flatten().chain(marks).any(|ink| ink.paint.material() == kind && match (ink.paint.solid(), now.solid()) {
            (Some(a), Some(b)) => a == b,
            // Two of its shades can be one color.
            _ => true,
        })
    }
    /// Set the cells that it paints in a window.
    fn mark_on(&self, grid: &mut Grid<bool>, window: &Within) {
        for layer in self.layers(window) { grid.set(&layer.painted(), true); }
    }
    /// The same thing with new paint where it is `mine`, and `covered` where nobody sees it.
    fn poured(&self, paint: Paint, covered: &Grid<bool>, mine: impl Fn(Point) -> bool) -> Self {
        let cells = self.cells(self.bounds());
        let grid = &cells.top;
        let ink = Ink { paint, since: self.shift };
        let new_cells: Vec<bool> = (0..grid.cells.len()).map(|i| mine(grid.place(i))).collect();
        let mut new = self.clone().renewed();
        for (over, slots) in [(false, &cells.under), (true, &grid.cells)] {
            let mut there: Vec<Slot> = (0..slots.len()).filter(|&i| new_cells[i] && slots[i] != 0 && (over || grid.cells[i] == 0)).map(|i| slots[i]).collect();
            there.sort_unstable();
            there.dedup();
            for slot in there {
                let mut state: Vec<Cell> = (0..slots.len()).map(|i| match slots[i] {
                    s if s != slot => if s == 0 && new_cells[i] && (over || grid.cells[i] == 0) { Cell::Poured } else { Cell::Out },
                    _ if covered.cells[i] || !over && grid.cells[i] != 0 => Cell::Hidden,
                    _ => if new_cells[i] { Cell::Poured } else { Cell::Other },
                }).collect();
                // A line that thins out has no other shape than its drops, and an edge under a line can not say that it
                // was filled.
                let specks = |ink: Option<Ink>| ink.is_some_and(|ink| ink.paint.leaves_specks());
                let whole = match slot { LINE if matches!(self.form, Form::Picture(_)) => false, LINE => !self.line.is_some_and(|ink| ink.paint.thins()) || self.whole, EDGE => !specks(self.edge.map(|e| e.1)) && !paint.leaves_specks(), _ => true };
                if whole && !state.contains(&Cell::Other) {
                    match slot {
                        INSIDE => new.inside = Some(ink),
                        EDGE => new.edge = new.edge.map(|(by, _)| (by, ink)),
                        LINE => (new.line, new.whole) = (Some(ink), true),
                        n => if let What::Pour { ink: old, .. } = &mut new.marks[usize::from(n - MARKS)].what { *old = ink; },
                    }
                    continue;
                }
                share(grid, &mut state);
                new.marks.push(Mark { base: self.to, what: What::Pour { rows: grid.rows(|i| state[i] == Cell::Poured).into(), ink, over } });
            }
        }
        new
    }
}
