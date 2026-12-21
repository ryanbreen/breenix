//! ISO 6709 compact coordinates used in zone1970.tab and by tzselect(8).
#[derive(Clone, Copy)]
pub struct Coord(f64, f64);

impl Coord {
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let s = std::str::from_utf8(bytes).ok()?;
        let split = s.get(1..)?.find(['+', '-'])? + 1;
        let lat = angle(&s[..split], 2)?;
        let lon = angle(&s[split..], 3)?;
        (lat.abs() <= 90. && lon.abs() <= 180.).then(|| Self(lat.to_radians(), lon.to_radians()))
    }

    // The haversine is monotonic in great-circle distance, including
    // for sites on opposite sides of the international date line.
    pub fn distance(self, other: Self) -> f64 {
        let hav = |a: f64| (a / 2.).sin().powi(2);
        hav(self.0 - other.0) + self.0.cos() * other.0.cos() * hav(self.1 - other.1)
    }
}

fn angle(s: &str, degrees: usize) -> Option<f64> {
    let sign = match s.as_bytes().first()? {
        b'+' => 1.,
        b'-' => -1.,
        _ => return None,
    };
    let s = &s[1..];
    let whole = s.split(['.', ',']).next()?;
    if !whole.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let rest = whole.len().checked_sub(degrees)?;
    if !matches!(rest, 0 | 2 | 4) {
        return None;
    }
    let part = |s: &str| s.replace(',', ".").parse::<f64>().ok();
    if !s
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b','))
    {
        return None;
    }
    let last = part(&s[if rest == 0 { 0 } else { whole.len() - 2 }..])?;
    if rest == 0 {
        return Some(sign * last);
    }
    let d = part(&s[..degrees])?;
    let (m, sec) = if rest == 2 {
        (last, 0.)
    } else {
        (part(&s[degrees..degrees + 2])?, last)
    };
    (m < 60. && sec < 60.).then_some(sign * (d + m / 60. + sec / 3600.))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dms_fraction_and_dateline() {
        let a = Coord::parse(b"+103000-1793000").unwrap();
        let b = Coord::parse(b"+1030.0+17930.0").unwrap();
        let c = Coord::parse(b"+10.50-174.5").unwrap();
        assert!(a.distance(b) < a.distance(c));
        assert!(Coord::parse(b"+1060-17930").is_none());
        assert!(Coord::parse(b"+10.50-181.0").is_none());
    }
}
