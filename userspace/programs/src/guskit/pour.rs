//! What a fill does to the things of a drawing. The region round the pressed pixel is the one that the canvas shows, and
//! each part of it belongs to what shows there:
//!
//! - The line or the inside of a thing gets the new paint, all of it when all that shows of it was in the region, and
//!   otherwise a mark for that part.
//! - The paper inside a thing that goes round it alone, as a circle does or a loop of the pen, becomes that thing's
//!   inside, so that it goes along.
//! - All other paper is poured itself.
//!
//! What lies hidden under other things gets what is nearest to it, so that taking those away leaves no hole. A shape
//! whose inside is bare while the paper round it is poured keeps a bare inside of its own, and the pour goes on under it.
use super::*;
use std::collections::VecDeque;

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
        let picture = self.picture();
        if !picture.has(at) { return; }
        let pixel = |p: Point| ((p.0 - picture.x) as usize, (p.1 - picture.y) as usize);
        let one = Area::new(at.0, at.1, 1, 1);
        // The thing that shows there, and its paint.
        let owner = self.scene.each(one).rev().find_map(|(spot, (_, _, thing))| match thing.layers(&within(one)).pop()? {
            Layer::Rows { paint, anchor, .. } => Some((spot, Some((paint, anchor)))),
            Layer::Levels { paint, anchor, levels, .. } => Some((spot, (levels[0] == coverage::FULL).then_some((paint, anchor)))),
        });
        let owner = owner.and_then(|(spot, ink)| Some((spot, ink?)));
        let (seen, anchor) = match owner {
            Some((_, (now, anchor))) if now.material() == 0 => ((now, 0), anchor),
            _ => (self.canvas.seen(pixel(at)), (0, 0)),
        };
        if Canvas::is_filled(paint, seen) { return; }
        let region = self.canvas.region(pixel(at), seen, (anchor.0 - picture.x, anchor.1 - picture.y));
        let area = Area::new(picture.x + region.columns.start as i32, picture.y + region.rows.start as i32, region.columns.len() as i32, region.rows.len() as i32);
        let filled = |p: Point| picture.has(p) && { let (x, y) = pixel(p); region.cells[y * picture.w as usize + x] };
        // Whose each pixel is: the number of the owner less one, 0 for the paper.
        let mut whose = Grid::new(area, 0usize);
        let mut left = Grid::new(area, false);
        left.set(&region.runs(picture.w as usize).into_iter().map(|(y, x)| (y + picture.y, x.start + picture.x..x.end + picture.x)).collect::<Vec<_>>(), true);
        let mut rest = left.cells.iter().filter(|l| **l).count();
        let mut owners: Vec<Spot> = Vec::new();
        if let Some((spot, _)) = owner {
            // The specks that a grain leaves bare are its own, whatever shows through.
            owners.push(spot);
            if seen.0.leaves_specks() {
                for i in 0..left.cells.len() {
                    let p = left.place(i);
                    let (x, y) = pixel(p);
                    if left.cells[i] && self.canvas.color(x, y) != seen.0.fill(p.0 - anchor.0, p.1 - anchor.1) { (left.cells[i], whose.cells[i]) = (false, 1); rest -= 1; }
                }
            }
        }
        for (spot, (_, _, thing)) in self.scene.each(area).rev() {
            if rest == 0 { break; }
            if !thing.can_show(seen) { continue; }
            let number = owners.iter().position(|o| *o == spot).unwrap_or(owners.len()) + 1;
            for layer in thing.layers(&within(area)).iter().rev() {
                let rows = match layer { Layer::Rows { rows, .. } => rows.clone(), Layer::Levels { area, levels, .. } => Grid { area: *area, cells: levels.clone() }.rows(|i| levels[i] > 0) };
                each_part(area, &rows, |part| for i in part { if left.cells[i] { (left.cells[i], whose.cells[i]) = (false, number); rest -= 1; } });
            }
            if number > owners.len() && whose.cells.contains(&number) { owners.push(spot); }
        }
        let mut again = area;
        // The numbers count from the topmost thing down, and no change here moves one.
        for (n, &spot) in owners.iter().enumerate() {
            let thing = self.scene.chunks[spot.0].things[spot.1].2.clone();
            let mine = |p: Point| whose.get(p) == Some(n + 1) && filled(p);
            let new = thing.poured(paint, &self.covered(spot, thing.bounds()), mine);
            again = again.with(thing.bounds());
            self.scene.set(spot, new);
        }
        let open: Vec<Row> = whose.rows(|i| whose.cells[i] == 0 && filled(whose.place(i)));
        if let Some(part) = extent(&open) {
            match self.round(&open, part) {
                Some((spot, cells)) => {
                    let bounds = cells.top.area;
                    self.pour_inside(spot, &cells, &open, Ink { paint, since: self.scene.chunks[spot.0].things[spot.1].2.shift }, false);
                    again = again.with(bounds);
                }
                None => again = again.with(self.pour_paper(&open, seen, anchor, paint)),
            }
        }
        self.again(again);
    }
    /// The cells of an area that things above one cover, or that lie beyond the canvas.
    fn covered(&self, spot: Spot, area: Area) -> Grid<bool> {
        let mut grid = Grid::new(area, true);
        let shown = area.shared(self.picture());
        if shown.is_empty() { return grid; }
        grid.set(&(shown.y..shown.y + shown.h).map(|y| (y, shown.x..shown.x + shown.w)).collect::<Vec<_>>(), false);
        for (_, (_, _, thing)) in self.scene.each(shown).filter(|(s, _)| *s > spot) { thing.mark_on(&mut grid, &within(shown)); }
        grid
    }
    /// The smallest thing that goes round all of these rows by itself.
    fn round(&self, rows: &[Row], part: Area) -> Option<(Spot, Cells)> {
        let around = part.wider(1);
        let mut found: Vec<_> = self.scene.each(part).filter(|(_, (_, area, thing))| area.shared(around) == around && !thing.is_dot())
            .map(|(spot, (_, area, thing))| (i64::from(area.w) * i64::from(area.h), spot, thing)).collect();
        found.sort_by_key(|(size, spot, _)| (*size, std::cmp::Reverse(*spot)));
        found.into_iter().find_map(|(_, spot, thing)| {
            let cells = thing.cells();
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
            Thing { inside: Some(ink), made: OnceLock::new(), ..(**thing).clone() }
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
    /// Pour rows of the paper that nothing alone goes round, where `seen` was. Returns the area that changed.
    fn pour_paper(&mut self, rows: &[Row], seen: (Paint, u8), anchor: Point, paint: Paint) -> Area {
        let picture = self.picture();
        let mut paper = Canvas::new(picture.w as usize, picture.h as usize);
        self.scene.bare(&mut paper, self.corner);
        let same = |a: &Canvas, b: &Canvas, i: usize| { let (x, y) = (i % picture.w as usize, i / picture.w as usize); a.color(x, y) == b.color(x, y) && a.materials().map_or(0, |m| m[i]) == b.materials().map_or(0, |m| m[i]) };
        let mut grid = Grid::new(picture, Cell::Hidden);
        for i in 0..grid.cells.len() { if same(&self.canvas, &paper, i) { grid.cells[i] = Cell::Other; } }
        grid.set(rows, Cell::Poured);
        let mut changed = extent(rows).unwrap_or_default();
        // Bare paper that the pour goes all the way round.
        let islands = {
            let (w, n) = (picture.w as usize, grid.cells.len());
            let mut out: Vec<bool> = grid.cells.iter().map(|c| *c == Cell::Poured).collect();
            let mut next: Vec<usize> = (0..n).filter(|i| (i % w == 0 || i % w == w - 1 || *i < w || *i >= n - w) && !out[*i]).collect();
            for &i in &next { out[i] = true; }
            while let Some(i) = next.pop() { for j in grid.beside(i) { if !std::mem::replace(&mut out[j], true) { next.push(j); } } }
            (0..n).filter(|i| !out[*i] && grid.cells[*i] == Cell::Other).map(|i| grid.place(i))
                .filter(|p| seen.1 == 0 && { let (x, y) = ((p.0 - picture.x) as usize, (p.1 - picture.y) as usize); self.canvas.color(x, y) == seen.0.fill(p.0 - anchor.0, p.1 - anchor.1) }).collect::<Vec<_>>()
        };
        if let Some(part) = Area::round(islands.iter().copied()) {
            let mut bare = Grid::new(part, false);
            for p in islands { if let Some(i) = bare.at(p) { bare.cells[i] = true; } }
            // The largest first, for what lies in it goes with it.
            let mut round: Vec<_> = self.scene.each(part).filter(|(_, (_, area, thing))| area.w > 2 && area.h > 2 && !thing.is_dot()).map(|(_, (id, area, _))| (i64::from(area.w) * i64::from(area.h), *id)).collect();
            round.sort_by_key(|(size, id)| (std::cmp::Reverse(*size), *id));
            for (_, id) in round {
                let Some(spot) = self.scene.find(id) else { continue };
                let thing = self.scene.chunks[spot.0].things[spot.1].2.clone();
                let bounds = thing.bounds();
                let some = bounds.shared(part);
                if !(some.y..some.y + some.h).any(|y| (some.x..some.x + some.w).any(|x| bare.get((x, y)) == Some(true))) { continue; }
                let cells = thing.cells();
                let inside = enclosed(&cells);
                let rows = cells.top.rows(|i| inside[i] && bare.get(cells.top.place(i)) == Some(true));
                let since = (thing.shift.0 - anchor.0, thing.shift.1 - anchor.1);
                if rows.is_empty() || !self.pour_inside(spot, &cells, &rows, Ink { paint: seen.0, since }, true) { continue; }
                bare.set(&rows, false);
                grid.set(&rows, Cell::Hidden);
                changed = changed.with(bounds);
            }
        }
        let mut cells = std::mem::take(&mut grid.cells);
        share(&grid, &mut cells);
        let rows = Grid { area: picture, cells }.rows_of(Cell::Poured);
        let Some(area) = extent(&rows) else { return changed };
        self.scene.paper(area, true, |tile, corner| tile.paint_rows(corner, &rows, paint, (0, 0)));
        // The soft edge of a letter shows what is poured under it.
        changed.with(area)
    }
}
impl Grid<Cell> {
    fn rows_of(&self, cell: Cell) -> Vec<Row> { self.rows(|i| self.cells[i] == cell) }
}
impl Scene {
    /// Copy the paper onto a white canvas with its first pixel at `corner`.
    fn bare(&self, canvas: &mut Canvas, corner: Point) {
        let (w, h) = canvas.dimensions();
        for ((i, j), tile) in self.paper.iter() { canvas.copy(tile, (i * TILE - corner.0, j * TILE - corner.1), &(0..w as i32, 0..h as i32)); }
    }
}
impl Thing {
    /// Whether a pixel of it can look so.
    fn can_show(&self, (now, kind): (Paint, u8)) -> bool {
        let marks = self.marks.iter().filter_map(|mark| match mark.what { What::Pour { ink, .. } => Some(ink), What::Cut { .. } => None });
        [self.line, self.inside, self.edge.map(|e| e.1)].into_iter().flatten().chain(marks).any(|ink| ink.paint.material() == kind && match (ink.paint.solid(), now.solid()) {
            (Some(a), Some(b)) => a == b,
            // Two of its shades can be one color.
            _ => true,
        })
    }
    /// Set the cells that it paints in a window.
    fn mark_on(&self, grid: &mut Grid<bool>, window: &Within) {
        for layer in self.layers(window) {
            match layer {
                Layer::Rows { rows, .. } => grid.set(&rows, true),
                Layer::Levels { area, levels, .. } => { let of = Grid { area, cells: levels }; grid.set(&of.rows(|i| of.cells[i] > 0), true); }
            }
        }
    }
    /// The same thing with new paint where it is `mine`, and `covered` where nobody sees it.
    fn poured(&self, paint: Paint, covered: &Grid<bool>, mine: impl Fn(Point) -> bool) -> Self {
        let cells = self.cells();
        let grid = &cells.top;
        let ink = Ink { paint, since: self.shift };
        let new_cells: Vec<bool> = (0..grid.cells.len()).map(|i| mine(grid.place(i))).collect();
        let mut new = Self { made: OnceLock::new(), ..self.clone() };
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
                let whole = match slot { LINE => !self.line.is_some_and(|ink| ink.paint.thins()) || self.whole, EDGE => !specks(self.edge.map(|e| e.1)) && !paint.leaves_specks(), _ => true };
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
