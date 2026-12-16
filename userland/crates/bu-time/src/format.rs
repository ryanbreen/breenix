use super::*;

/// File listing formats, in old/recent order.
#[derive(Debug, Clone, Copy)]
pub struct TimeStyle<'a> {
    old: &'a str,
    recent: &'a str,
}
impl<'a> TimeStyle<'a> {
    pub fn resolve(option: Option<&'a str>, env: Option<&'a str>) -> Result<Self> {
        Self::parse(option.or(env).unwrap_or("locale"))
    }
    pub fn parse(s: &'a str) -> Result<Self> {
        let s = s.strip_prefix("posix-").unwrap_or(s);
        let (old, recent) = match s {
            "full-iso" => ("%F %T.%N %z", "%F %T.%N %z"),
            "long-iso" => ("%F %R", "%F %R"),
            "iso" => ("%F ", "%m-%d %R"),
            "locale" => ("%b %e  %Y", "%b %e %R"),
            _ => {
                let fmt = s.strip_prefix('+').ok_or(Error::Style)?;
                let pair = fmt.split_once('\n').unwrap_or((fmt, fmt));
                if pair.1.contains('\n') {
                    return Err(Error::Style);
                }
                pair
            }
        };
        Ok(Self { old, recent })
    }
    pub fn format(&self, z: &Zone, t: Timestamp, now: Timestamp) -> Result<String> {
        let age = now.nanos() - t.nanos();
        let recent = (0..15_778_476 * BILLION).contains(&age);
        z.format(t, if recent { self.recent } else { self.old })
    }
}

fn offset(east: i64, colons: usize) -> String {
    let n = east.abs();
    let (h, m, s) = (n / 3600, n / 60 % 60, n % 60);
    let sign = if east < 0 { '-' } else { '+' };
    match colons {
        0 => format!("{sign}{h:02}{m:02}"),
        3 if m == 0 && s == 0 => format!("{sign}{h:02}"),
        1 => format!("{sign}{h:02}:{m:02}"),
        3 if s == 0 => format!("{sign}{h:02}:{m:02}"),
        _ => format!("{sign}{h:02}:{m:02}:{s:02}"),
    }
}
fn iso(day: i64) -> (i64, i64) {
    let thursday = day + 3 - (weekday(day) + 6) % 7;
    let year = civil(thursday).0;
    (year, (thursday - jan(year)) / 7 + 1)
}
impl Zone {
    /// strftime with GNU date extensions. Unknown conversions stay literal.
    pub fn format(&self, t: Timestamp, fmt: &str) -> Result<String> {
        let zone = self.at(t.sec);
        let wall = t.sec + zone.east;
        let day = wall.div_euclid(DAY);
        let (y, m, d) = civil(day);
        let w = weekday(day);
        let dow = DAYS[w as usize];
        let month = MONTHS[m as usize - 1];
        let (h, min, s) = (
            wall.div_euclid(3600).rem_euclid(24),
            wall.div_euclid(60).rem_euclid(60),
            wall.rem_euclid(60),
        );
        let clock = (h + 11) % 12 + 1;
        let period = if h < 12 { "AM" } else { "PM" };
        let mut out = String::new();
        let mut iter = fmt.char_indices().peekable();
        while let Some((start, ch)) = iter.next() {
            if ch != '%' {
                out.push(ch);
                continue;
            }
            let mut pad = None;
            let mut upper = false;
            let mut swap = false;
            while let Some(&(_, c)) = iter.peek() {
                match c {
                    '_' | '-' | '0' | '+' => pad = Some(c),
                    '^' => upper = true,
                    '#' => swap = true,
                    _ => break,
                }
                iter.next();
            }
            let mut width = 0;
            while let Some((_, c)) = iter.next_if(|(_, c)| c.is_ascii_digit()) {
                width = width * 10 + (c as usize - '0' as usize);
                if width > 1_048_576 {
                    return Err(Error::Width);
                }
            }
            iter.next_if(|(_, c)| matches!(c, 'E' | 'O'));
            let mut colons = 0;
            while iter.next_if(|(_, c)| *c == ':').is_some() {
                colons += 1
            }
            let Some((end, c)) = iter.next() else {
                out.push_str(&fmt[start..]);
                break;
            };
            let literal = &fmt[start..end + c.len_utf8()];
            if colons > 3 || colons > 0 && c != 'z' {
                out.push_str(literal);
                continue;
            }
            let mut natural = 0;
            let mut num = |n: i64, len: usize| {
                natural = len;
                n.to_string()
            };
            let mut field = match c {
                '%' => "%".into(),
                'n' => "\n".into(),
                't' => "\t".into(),
                'a' => dow[..3].into(),
                'A' => dow.into(),
                'b' | 'h' => month[..3].into(),
                'B' => month.into(),
                'c' => self.format(t, "%a %b %e %T %Y")?,
                'C' => num(y.div_euclid(100), 2),
                'd' | 'e' => num(d, 2),
                'D' | 'x' => self.format(t, "%m/%d/%y")?,
                'F' => {
                    let year = if width > 6 || pad.is_some() {
                        let f = pad.unwrap_or('0');
                        self.format(t, &format!("%{f}{}Y", width.saturating_sub(6).max(1)))?
                    } else {
                        self.format(t, "%Y")?
                    };
                    format!("{year}-{m:02}-{d:02}")
                }
                'g' => num(iso(day).0.rem_euclid(100), 2),
                'G' => num(iso(day).0, 4),
                'H' | 'k' => num(h, 2),
                'I' | 'l' => num(clock, 2),
                'j' => num(day - jan(y) + 1, 3),
                'm' => num(m, 2),
                'M' => num(min, 2),
                'N' => {
                    let n = if width == 0 { 9 } else { width };
                    let mut v = format!("{:09}", t.nano);
                    v.truncate(n);
                    if pad == Some('-') && width == 0 {
                        // Bare %-N uses the capture reference's microsecond resolution.
                        v.truncate(6);
                    } else if matches!(pad, Some('_' | '-')) {
                        v.truncate(v.trim_end_matches('0').len().max(1));
                    }
                    if pad != Some('-') {
                        v.extend(std::iter::repeat_n(
                            if pad == Some('_') { ' ' } else { '0' },
                            n.saturating_sub(v.len()),
                        ))
                    }
                    out.push_str(&v);
                    continue;
                }
                'p' => period.into(),
                'P' => period.to_ascii_lowercase(),
                'q' => num((m + 2) / 3, 1),
                'r' => format!("{clock:02}:{min:02}:{s:02} {period}"),
                'R' => format!("{h:02}:{min:02}"),
                's' => num(t.sec, 1),
                'S' => num(s, 2),
                'T' | 'X' => format!("{h:02}:{min:02}:{s:02}"),
                'u' => num((w + 6) % 7 + 1, 1),
                'U' => num((day - jan(y) + 7 - w) / 7, 2),
                'V' => num(iso(day).1, 2),
                'w' => num(w, 1),
                'W' => num((day - jan(y) + 7 - (w + 6) % 7) / 7, 2),
                'y' => num(y.rem_euclid(100), 2),
                'Y' => num(y, 4),
                'z' => {
                    let mut text = offset(zone.east, colons);
                    natural = text.len();
                    if matches!(pad, Some('-' | '_')) {
                        let tail = &text[1..];
                        let hours = tail.split(':').next().unwrap();
                        let skip = hours
                            .len()
                            .saturating_sub(1)
                            .min(hours.len() - hours.trim_start_matches('0').len());
                        text.replace_range(1..1 + skip, "");
                    }
                    text
                }
                'Z' => zone.name.clone(),
                _ => literal.into(),
            };
            if upper || swap && matches!(c, 'a' | 'A' | 'b' | 'B' | 'h') {
                field.make_ascii_uppercase()
            }
            if swap && matches!(c, 'Z' | 'p') {
                field.make_ascii_lowercase()
            }
            if pad == Some('+')
                && matches!(c, 'Y' | 'G' | 'C')
                && !field.starts_with('-')
                && (width > natural || field.len() > natural)
            {
                field.insert(0, '+')
            }
            let len = if width == 0 { natural } else { width };
            let fill = match pad {
                Some('_') => ' ',
                Some('0' | '+') => '0',
                _ if natural == 0 || matches!(c, 'e' | 'k' | 'l') => ' ',
                _ => '0',
            };
            if pad != Some('-') && len > field.len() {
                let n = len - field.len();
                if fill == '0' && field.starts_with(['-', '+']) {
                    out.push(field.remove(0))
                }
                out.extend(std::iter::repeat_n(fill, n));
            }
            out.push_str(&field);
        }
        Ok(out)
    }
}
#[test]
fn nanosecond_padding() {
    let zone = Zone::utc();
    let render = |ns| {
        zone.format(
            Timestamp::new(1, ns).unwrap(),
            "%s%-N|%_N|%-3N|%_3N|%-9N|%N",
        )
        .unwrap()
    };
    assert_eq!(render(0), "1000000|0        |0|0  |0|000000000");
    assert_eq!(render(120_000_000), "1120000|12       |12|12 |12|120000000");
    assert_eq!(
        render(123_456_789),
        "1123456|123456789|123|123|123456789|123456789"
    );
}
