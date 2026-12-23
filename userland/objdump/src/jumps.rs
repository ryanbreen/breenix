//! The lines that --visualize-jumps draws from each jump to its target.
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Colors {
    Off,
    Basic,
    Extended,
}

/// Every jump to one address, drawn as one line.
struct Arrow {
    target: u64,
    sources: Vec<u64>,
    top: u64,
    bottom: u64,
    lane: usize,
}
pub struct Art {
    arrows: Vec<Arrow>,
    lanes: usize,
    colors: Colors,
}

impl Art {
    /// `jumps` holds the address and the target of each jump.
    pub fn new(jumps: impl Iterator<Item = (u64, u64)>, colors: Colors) -> Self {
        let mut targets: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
        for (source, target) in jumps {
            targets.entry(target).or_default().push(source);
        }
        let mut arrows: Vec<Arrow> = targets
            .into_iter()
            .map(|(target, sources)| Arrow {
                top: sources.iter().copied().fold(target, u64::min),
                bottom: sources.iter().copied().fold(target, u64::max),
                target,
                sources,
                lane: 0,
            })
            .collect();
        // Short lines stay close to the code.
        arrows.sort_by_key(|a| (a.bottom - a.top, a.top));
        let mut lanes: Vec<Vec<(u64, u64)>> = Vec::new();
        for a in &mut arrows {
            let free = |used: &Vec<(u64, u64)>| {
                used.iter()
                    .all(|(top, bottom)| a.bottom < *top || *bottom < a.top)
            };
            a.lane = lanes.iter().position(free).unwrap_or(lanes.len());
            if a.lane == lanes.len() {
                lanes.push(Vec::new())
            }
            lanes[a.lane].push((a.top, a.bottom));
        }
        Self {
            arrows,
            lanes: lanes.len(),
            colors,
        }
    }

    /// The drawing beside one instruction.
    pub fn row(&self, address: u64) -> String {
        if self.lanes == 0 {
            return String::new();
        }
        let width = self.lanes * 3;
        let mut cells: Vec<(char, Option<usize>)> = vec![(' ', None); width];
        let column = |a: &Arrow| width - 3 * (a.lane + 1);
        let mut here: Vec<(usize, &Arrow)> = self
            .arrows
            .iter()
            .enumerate()
            .filter(|(_, a)| a.target == address || a.sources.contains(&address))
            .collect();
        here.sort_by_key(|(_, a)| column(a));
        let (mut from, mut to) = (false, false);
        for (i, a) in &here {
            cells[column(a)..].fill(('-', Some(*i)));
            if a.sources.contains(&address) {
                from = true
            } else {
                to = true
            }
        }
        for (i, a) in &here {
            let corner = match address {
                n if n == a.top => ',',
                n if n == a.bottom => '\'',
                // Jumps from above and from below meet at their target.
                n if n == a.target => '>',
                _ => '+',
            };
            cells[column(a)] = (corner, Some(*i));
        }
        for (i, a) in self.arrows.iter().enumerate() {
            let beside = here.iter().any(|(j, _)| *j == i);
            if a.top < address && address < a.bottom && !beside {
                cells[column(a)] = ('|', Some(i))
            }
        }
        if let Some(last) = cells.last_mut().filter(|_| to) {
            last.0 = if from { 'X' } else { '>' }
        }
        let mut out = String::new();
        let mut color = None;
        for (c, owner) in cells {
            if self.colors != Colors::Off && owner != color {
                match owner {
                    Some(i) => out += &self.color(i),
                    None => out += "\x1b[0m",
                }
                color = owner
            }
            out.push(c)
        }
        if color.is_some() {
            out += "\x1b[0m"
        }
        out.push(' ');
        out
    }

    fn color(&self, arrow: usize) -> String {
        if self.colors == Colors::Extended {
            format!("\x1b[38;5;{}m", 124 + arrow * 37 % 108)
        } else {
            format!("\x1b[{}m", 31 + arrow % 6)
        }
    }
}

#[test]
fn nested_and_adjacent_jumps_share_lanes() {
    // 0 jumps to 16, 4 to 8, and 20 back to 12.
    let art = Art::new([(0, 16), (4, 8), (20, 12)].into_iter(), Colors::Off);
    let rows: Vec<_> = (0..24).step_by(4).map(|a| art.row(a)).collect();
    assert_eq!(
        rows,
        [",----- ", "|  ,-- ", "|  '-> ", "|  ,-> ", "'--|-> ", "   '-- "]
    );
}
