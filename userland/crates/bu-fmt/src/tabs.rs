//! Explicit tab stops followed by either absolute or relative repeats.
pub struct Stops {
    points: Vec<usize>,
    repeat: Option<(usize, usize)>,
}
impl Stops {
    pub fn parse(list: &str) -> Result<Self, String> {
        let mut points = Vec::new();
        let mut repeat = None;
        for item in list.split([',', ' ', '\t']).filter(|s| !s.is_empty()) {
            if repeat.is_some() {
                return Err("repeat interval must be last".into());
            }
            let n = item
                .strip_prefix(['+', '/'])
                .unwrap_or(item)
                .parse::<usize>()
                .map_err(|_| format!("invalid tab size: ‘{item}’"))?;
            if n == 0 {
                return Err("tab size cannot be 0".into());
            }
            let last = points.last().copied().unwrap_or(0);
            if item.starts_with(['+', '/']) {
                repeat = Some((if item.starts_with('+') { last } else { 0 }, n))
            } else if n <= last {
                return Err("tab sizes must be ascending".into());
            } else {
                points.push(n)
            }
        }
        if repeat.is_none() && points.len() <= 1 {
            repeat = Some((0, points.pop().unwrap_or(8)))
        }
        Ok(Self { points, repeat })
    }
    pub fn next(&self, col: usize) -> Option<usize> {
        if let Some(&stop) = self.points.get(self.points.partition_point(|&n| n <= col)) {
            return Some(stop);
        }
        let (origin, step) = self.repeat?;
        col.checked_add(step - (col - origin) % step)
    }
}
