/// A text row as last drawn.
#[derive(Clone, Copy)]
struct Shown<'a> {
    text: &'a [grid::Cell],
    cursor: Option<usize>,
}

/// What each text row of the screen shows, once it is drawn: the rows' cells in one
/// allocation made with the screen, so a redraw records its row in place. A row allocated
/// per redraw made the console's heap depend on whether the screen was drawn when a suite
/// read memory, and spread the rows' size class over the suite's slabs (DEV-144(2)(b)).
struct ShownRows {
    cols: usize,
    cells: Vec<grid::Cell>,
    /// Per row: unset until drawn, then the cursor column it was drawn with.
    drawn: Vec<Option<Option<usize>>>,
}

impl ShownRows {
    fn new(rows: usize, cols: usize) -> Option<Self> {
        let mut cells = Vec::new();
        let mut drawn = Vec::new();
        cells.try_reserve_exact(rows.checked_mul(cols)?).ok()?;
        drawn.try_reserve_exact(rows).ok()?;
        cells.resize(rows * cols, grid::BLANK);
        drawn.resize(rows, None);
        Some(Self { cols, cells, drawn })
    }

    fn len(&self) -> usize {
        self.drawn.len()
    }

    /// Row `row` as drawn, if it is.
    fn get(&self, row: usize) -> Option<Shown<'_>> {
        let cursor = (*self.drawn.get(row)?)?;
        Some(Shown { text: &self.cells[row * self.cols..(row + 1) * self.cols], cursor })
    }

    /// Record row `row` as drawn with `text` (one row of the grid) and `cursor`.
    fn set(&mut self, row: usize, text: &[grid::Cell], cursor: Option<usize>) {
        if row >= self.len() || text.len() != self.cols {
            return;
        }
        self.cells[row * self.cols..(row + 1) * self.cols].copy_from_slice(text);
        self.drawn[row] = Some(cursor);
    }

    /// Row `row` must be drawn again.
    fn clear(&mut self, row: usize) {
        if let Some(drawn) = self.drawn.get_mut(row) {
            *drawn = None;
        }
    }

    fn clear_all(&mut self) {
        self.drawn.fill(None);
    }

    fn all_drawn(&self) -> bool {
        self.drawn.iter().all(Option::is_some)
    }

    /// The drawn rows, in order.
    fn rows(&self) -> impl Iterator<Item = Shown<'_>> {
        (0..self.len()).filter_map(|row| self.get(row))
    }

    #[cfg(target_arch = "x86_64")]
    fn heap_bytes(&self) -> usize {
        self.cells.capacity() * core::mem::size_of::<grid::Cell>()
            + self.drawn.capacity() * core::mem::size_of::<Option<Option<usize>>>()
    }
}
