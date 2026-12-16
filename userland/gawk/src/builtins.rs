//! Operations needing awk's argument semantics (regexes and array or
//! lvalue arguments) are dispatched before ordinary scalar evaluation.
use super::*;
use bu_time::{Timestamp, Zone};
use std::cmp::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};
use Value::{Arr, Big, Input, Num, Str, Unset};

fn kind(v: &Value) -> &'static str {
    match v {
        Num(_) | Big(_) => "number",
        Input(_) if v.numeric() => "strnum",
        Input(_) | Str(_) => "string",
        Unset => "untyped",
        Arr(_) => "array",
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |x| x.as_secs() as i64)
}

fn zone(utc: bool) -> Zone {
    if utc {
        return Zone::utc();
    }
    Zone::load(std::env::var("TZ").ok().as_deref()).unwrap_or_else(|_| Zone::utc())
}

// Normalize overflowing months, days and times before applying the local
// zone. Relative days are calendar days even across a daylight saving change.
fn mktime(s: &str, utc: bool) -> Option<i64> {
    let mut parts = s.split_whitespace();
    let mut next = || parts.next()?.parse::<i32>().ok().map(i64::from);
    let y = next()?;
    let month = next()? - 1;
    let days = next()? - 1;
    let clock = next()? * 3600 + next()? * 60 + next()?;
    let year = y + month.div_euclid(12);
    let month = month.rem_euclid(12) + 1;
    let day = days + clock.div_euclid(86400);
    let sec = clock.rem_euclid(86400);
    let stamp = format!(
        "{day} days {year:04}-{month:02}-01 {:02}:{:02}:{:02}",
        sec / 3600,
        sec / 60 % 60,
        sec % 60
    );
    zone(utc)
        .parse(&stamp, Timestamp::new(0, 0).ok()?)
        .ok()
        .map(Timestamp::seconds)
}

fn fields_by_width(s: &[u8], spec: &str, bytes: bool) -> Res<Vec<Vec<u8>>> {
    let mut fields = Vec::new();
    let mut chars = units(s, bytes).peekable();
    for word in spec.split_whitespace() {
        let (skip, width) = word.split_once(':').unwrap_or(("0", word));
        let n = skip
            .parse::<usize>()
            .map_err(|_| "invalid FIELDWIDTHS skip")?;
        if n > 0 {
            chars.nth(n - 1);
        }
        if chars.peek().is_none() {
            break;
        }
        if width == "*" {
            fields.push(chars.collect::<ByteString>().0);
            break;
        }
        let size = width
            .parse::<usize>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or("invalid FIELDWIDTHS width")?;
        fields.push(chars.by_ref().take(size).collect::<ByteString>().0);
    }
    Ok(fields)
}

pub(super) fn csv_fields(s: &[u8]) -> Vec<Vec<u8>> {
    let mut fields = Vec::new();
    let mut chars = s.iter().copied().peekable();
    while chars.peek().is_some() {
        let mut quoted = chars.peek() == Some(&b'"');
        if quoted {
            chars.next();
        }
        let mut field = Vec::new();
        loop {
            match chars.next() {
                Some(b'"') if quoted => {
                    if chars.peek() == Some(&b'"') {
                        chars.next();
                        field.push(b'"');
                    } else {
                        quoted = false;
                    }
                }
                Some(b',') if !quoted => {
                    fields.push(field);
                    if chars.peek().is_none() {
                        fields.push(Vec::new());
                    }
                    break;
                }
                Some(c) => field.push(c),
                None => {
                    fields.push(field);
                    break;
                }
            }
        }
    }
    fields
}

#[derive(Default)]
struct Pieces {
    fields: Vec<Vec<u8>>,
    separators: Vec<(usize, Vec<u8>)>,
}
impl Pieces {
    fn sep(&mut self, s: &[u8]) {
        self.separators.push((self.fields.len(), s.to_owned()));
    }
}

impl Vm {
    pub(super) fn split_fields(&self, s: &[u8]) -> Res<Vec<Vec<u8>>> {
        if self.cfg.csv {
            return Ok(csv_fields(s));
        }
        if self.mode == "FIELDWIDTHS" {
            return fields_by_width(s, &syntax(&self.get("FIELDWIDTHS").text()), self.cfg.bytes);
        }
        let by_field = self.mode == "FPAT";
        let spec = self.get(if by_field { "FPAT" } else { "FS" }).text();
        let paragraph = self.get("RS").text().is_empty();
        Ok(self
            .split_text(s, &spec, by_field, false, paragraph)?
            .fields)
    }

    // split() discards empty delimiter matches, whereas patsplit() may
    // produce empty fields. Store separator indices alongside the text
    // because only some splitting modes have a leading separator.
    fn split_text(
        &self,
        s: &[u8],
        spec: &[u8],
        by_field: bool,
        literal_regex: bool,
        paragraph: bool,
    ) -> Res<Pieces> {
        let mut out = Pieces::default();
        if s.is_empty() {
            return Ok(out);
        }
        let space = !by_field && !literal_regex && spec == b" ";
        if !by_field && !literal_regex && spec.is_empty() {
            for c in units(s, self.cfg.bytes) {
                if !out.fields.is_empty() {
                    out.sep(b"");
                }
                out.fields.push(ByteString::from_iter([c]).0);
            }
            return Ok(out);
        }
        if !by_field && !literal_regex && !space && units(spec, self.cfg.bytes).nth(1).is_none() {
            let mut start = 0;
            let mut i = 0;
            for c in units(s, self.cfg.bytes) {
                let end = i + c.width();
                let sep = &s[i..end];
                if spec == sep || paragraph && sep == b"\n" {
                    out.fields.push(s[start..i].to_vec());
                    out.sep(sep);
                    start = end;
                }
                i = end;
            }
            out.fields.push(s[start..].to_owned());
            return Ok(out);
        }
        let re = self.regex(if space { b"[ \t\n]+" } else { spec })?;
        let (mut from, mut end) = (0, 0);
        let subject = Subject::new(s, self.cfg.bytes);
        while let Some(range) = re
            .find_at_bytes(&subject.text, subject.start(from))
            .map_err(|e| e.to_string())?
        {
            let m = subject.span(range);
            if !m.is_empty() || (by_field && (m.start != end || end == 0)) {
                if by_field {
                    out.sep(&s[end..m.start]);
                    out.fields.push(s[m.clone()].to_owned());
                } else {
                    if !space || m.start > 0 {
                        out.fields.push(s[end..m.start].to_owned());
                    }
                    out.sep(&s[m.clone()]);
                }
                end = m.end;
            }
            from = m.end;
            if m.is_empty() {
                let Some(c) = units(&s[from..], self.cfg.bytes).next() else {
                    break;
                };
                from += c.width();
            }
        }
        if by_field {
            out.sep(&s[end..]);
        } else if !space || end < s.len() {
            out.fields.push(s[end..].to_owned());
        }
        Ok(out)
    }
}
impl Evaluator<'_> {
    async fn split_call(&mut self, args: &[Expr], by_field: bool) -> Res<Value> {
        let s = self.eval_string(&args[0]).await?;
        let dest = self.array(&args[1]).await?;
        let parts = if !by_field && args.len() == 2 && self.cfg.csv {
            Pieces {
                fields: csv_fields(&s),
                ..Default::default()
            }
        } else {
            let spec = if let Some(arg) = args.get(2) {
                self.pattern(arg).await?
            } else {
                self.get(if by_field { "FPAT" } else { "FS" }).text()
            };
            self.split_text(
                &s,
                &spec,
                by_field,
                matches!(args.get(2), Some(Expr::Regex(_))),
                false,
            )?
        };
        if let Some(arg) = args.get(3) {
            let sep = self.array(arg).await?;
            if std::rc::Rc::ptr_eq(&sep, &dest) {
                return Err("cannot use the same array for fields and separators".into());
            }
            *sep.borrow_mut() = parts
                .separators
                .into_iter()
                .map(|(i, s)| (i.to_string().into_bytes(), Str(s)))
                .collect();
        }
        let n = parts.fields.len();
        *dest.borrow_mut() = parts
            .fields
            .into_iter()
            .enumerate()
            .map(|(i, s)| ((i + 1).to_string().into_bytes(), Input(s)))
            .collect();
        Ok(Num(n as f64))
    }

    async fn match_call(&mut self, args: &[Expr]) -> Res<Value> {
        let s = self.eval_string(&args[0]).await?;
        let pat = self.pattern(&args[1]).await?;
        let caps = Subject::new(&s, self.cfg.bytes)
            .captures(&self.regex(&pat)?, 0)?
            .unwrap_or_default();
        let mut start = 0.0;
        let mut length = -1.0;
        let dest = if let Some(a) = args.get(2) {
            Some(self.array(a).await?)
        } else {
            None
        };
        if let Some(a) = &dest {
            a.borrow_mut().clear();
        }
        let sep = self.get("SUBSEP").text();
        for (i, r) in caps.into_iter().enumerate() {
            if let Some(r) = r {
                let offset = units(&s[..r.start], self.cfg.bytes).count() as f64 + 1.0;
                let text = &s[r];
                let count = units(text, self.cfg.bytes).count() as f64;
                if i == 0 {
                    start = offset;
                    length = count;
                }
                if let Some(a) = &dest {
                    let mut a = a.borrow_mut();
                    a.insert(i.to_string().into_bytes(), Str(text.to_owned()));
                    a.insert(
                        [i.to_string().as_bytes(), &sep, b"start"].concat(),
                        Num(offset),
                    );
                    a.insert(
                        [i.to_string().as_bytes(), &sep, b"length"].concat(),
                        Num(count),
                    );
                }
            }
        }
        self.set("RSTART", Num(start));
        self.set("RLENGTH", Num(length));
        Ok(Num(start))
    }

    async fn substitute(&mut self, name: &str, args: &[Expr]) -> Res<Value> {
        let pat = self.pattern(&args[0]).await?;
        let re = self.regex(&pat)?;
        let replacement = self.eval_string(&args[1]).await?;
        let gensub = name == "gensub";
        let nth = match name {
            "sub" => 1,
            "gensub" => {
                let how = self.eval(&args[2]).await?;
                if matches!(how.text().first(), Some(b'g' | b'G')) {
                    0
                } else {
                    (how.num() as usize).max(1)
                }
            }
            _ => 0,
        };
        let target = args.get(if gensub { 3 } else { 2 });
        let place = if let Some(t) = target.filter(|_| !gensub) {
            Some(self.place(t).await?)
        } else {
            None
        };
        let original = match (&place, target) {
            (Some(p), _) => self.read(p)?,
            (None, Some(t)) => self.eval(t).await?,
            _ => self.whole_record()?,
        };
        let s = self.as_string(&original)?;
        let mut out = Vec::new();
        let (mut from, mut end, mut count) = (0, 0, 0);
        let subject = Subject::new(&s, self.cfg.bytes);
        while let Some(caps) = subject.captures(&re, from)? {
            let m = caps[0].as_ref().ok_or("missing match")?;
            // An empty match adjacent to the previous nonempty match does
            // not count. Otherwise consume one character to ensure progress.
            if !m.is_empty() || end == 0 || m.start != end {
                count += 1;
                out.extend_from_slice(&s[end..m.start]);
                end = m.end;
                if nth == 0 || count == nth {
                    replace(&mut out, &s, &caps, &replacement, gensub);
                    if nth != 0 {
                        break;
                    }
                } else {
                    out.extend_from_slice(&s[m.clone()]);
                }
            }
            from = m.end;
            if m.is_empty() {
                let Some(c) = units(&s[from..], self.cfg.bytes).next() else {
                    break;
                };
                from += c.width();
            }
        }
        out.extend_from_slice(&s[end..]);
        if gensub {
            return Ok(if count == 0 || count < nth {
                original
            } else {
                Str(out)
            });
        }
        if count > 0 {
            match place {
                Some(p) => self.store(p, Str(out))?,
                None => self.record(out)?,
            }
        } else if let Some(Place::Field(i)) = place {
            if i > self.fields.len() {
                // Finish any earlier assignment before extending NF without rebuilding $0.
                self.whole_record()?;
                self.fields.resize(i, Unset);
                self.set("NF", Num(i as f64));
            }
        }
        Ok(Num(count as f64))
    }

    pub(super) async fn keys(&mut self, a: &Array, order: &str) -> Res<Vec<Vec<u8>>> {
        stack::boxed(self.stack, async move {
            // Release the borrow before invoking a user comparator: the function
            // is free to look up other elements of the array being sorted.
            let mut entries: Vec<_> = a
                .borrow()
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let icase = self.get("IGNORECASE").num() != 0.0;
            let bytes = self.cfg.bytes;
            let compare = |x: &[u8], y: &[u8]| {
                if icase {
                    folded(x, bytes)
                        .cmp(folded(y, bytes))
                        .then_with(|| x.cmp(y))
                } else {
                    x.cmp(y)
                }
            };
            let desc = order.ends_with("_desc");
            let key = order
                .strip_suffix("_asc")
                .or_else(|| order.strip_suffix("_desc"))
                .unwrap_or(order);
            if !key.is_empty()
                && !matches!(
                    key,
                    "@unsorted" | "@ind_str" | "@ind_num" | "@val_str" | "@val_num" | "@val_type"
                )
            {
                // A user comparator can itself call awk. Merge runs explicitly so
                // no synchronous sort callback has to drive another interpreter.
                let mut indices: Vec<_> = (0..entries.len()).collect();
                let mut out = Vec::with_capacity(indices.len());
                let mut width = 1;
                while width < indices.len() {
                    for run in indices.chunks(2 * width) {
                        let (mut left, mut right) = run.split_at(width.min(run.len()));
                        while let (Some(&a), Some(&b)) = (left.first(), right.first()) {
                            let (i, v) = &entries[a];
                            let (j, w) = &entries[b];
                            let args = vec![Str(i.clone()), v.clone(), Str(j.clone()), w.clone()];
                            if self.invoke(order, args, HashMap::new()).await?.num() > 0. {
                                out.push(b);
                                right = &right[1..];
                            } else {
                                out.push(a);
                                left = &left[1..];
                            }
                        }
                        out.extend_from_slice(left);
                        out.extend_from_slice(right);
                    }
                    std::mem::swap(&mut indices, &mut out);
                    out.clear();
                    width *= 2;
                }
                return Ok(indices.into_iter().map(|i| entries[i].0.clone()).collect());
            }
            entries.sort_by(|(i, v), (j, w)| {
                let cmp = match key {
                    "" | "@unsorted" => return Ordering::Equal,
                    "@ind_str" => compare(i, j),
                    "@ind_num" => prefix(i).total_cmp(&prefix(j)),
                    "@val_str" => compare(&v.text(), &w.text()),
                    "@val_num" => v
                        .num()
                        .total_cmp(&w.num())
                        .then_with(|| compare(&v.text(), &w.text())),
                    "@val_type" => {
                        let rank = |v: &Value| match kind(v) {
                            "untyped" => 0,
                            "number" | "strnum" => 1,
                            "array" => 3,
                            _ => 2,
                        };
                        rank(v).cmp(&rank(w)).then_with(|| {
                            if rank(v) == 2 {
                                compare(&v.text(), &w.text())
                            } else {
                                v.cmp_value(w)
                            }
                        })
                    }
                    _ => unreachable!(),
                }
                .then_with(|| i.cmp(j));
                if desc {
                    cmp.reverse()
                } else {
                    cmp
                }
            });
            Ok(entries.into_iter().map(|(i, _)| i).collect())
        })
        .await
    }

    async fn sort_array(&mut self, args: &[Expr], indices: bool) -> Res<Value> {
        let a = self.array(&args[0]).await?;
        let dest = if let Some(e) = args.get(1) {
            self.array(e).await?
        } else {
            a.clone()
        };
        let order = if let Some(e) = args.get(2) {
            syntax(&self.eval(e).await?.text())
        } else if indices {
            "@ind_str_asc".to_owned()
        } else {
            "@val_type_asc".to_owned()
        };
        let keys = self.keys(&a, &order).await?;
        let n = keys.len();
        let values = keys
            .into_iter()
            .enumerate()
            .map(|(pos, key)| {
                let val = if indices {
                    Str(key)
                } else {
                    a.borrow().get(&key).cloned().unwrap_or(Unset)
                };
                ((pos + 1).to_string().into_bytes(), val)
            })
            .collect();
        *dest.borrow_mut() = values;
        Ok(Num(n as f64))
    }

    pub(super) async fn builtin(&mut self, name: &str, args: &[Expr]) -> Res<Value> {
        stack::boxed(self.stack, async move {
            let (min, max) = match name {
                "rand" | "systime" => (0, 0),
                "length" | "srand" => (0, 1),
                "strftime" => (0, 3),
                "mktime" => (1, 2),
                "dcgettext" => (1, 3),
                "sprintf" => (1, usize::MAX),
                "and" | "or" | "xor" => (2, usize::MAX),
                "asort" | "asorti" => (1, 3),
                "gensub" => (3, 4),
                "gsub" | "sub" | "substr" | "match" => (2, 3),
                "patsplit" | "split" => (2, 4),
                "atan2" | "index" | "lshift" | "rshift" => (2, 2),
                _ => (1, 1),
            };
            if !(min..=max).contains(&args.len()) {
                return Err(format!("invalid number of arguments to {name}").into());
            }
            match name {
                "split" | "patsplit" => return self.split_call(args, name == "patsplit").await,
                "match" => return self.match_call(args).await,
                "gensub" | "gsub" | "sub" => return self.substitute(name, args).await,
                "asort" | "asorti" => return self.sort_array(args, name == "asorti").await,
                _ => {}
            }
            let mut values = Vec::with_capacity(args.len());
            for arg in args {
                values.push(self.eval(arg).await?);
            }
            let x = match values.first() {
                Some(v) => v.clone(),
                None if name == "length" => self.whole_record()?,
                None => Unset,
            };
            let n = x.num();
            let second = || values[1].num();
            Ok(match name {
                "length" => Num(match x {
                    Arr(a) => a.borrow().len(),
                    _ => units(&self.as_string(&x)?, self.cfg.bytes).count(),
                } as f64),
                "typeof" => Str(kind(&x).into()),
                "isarray" => Value::from(matches!(x, Arr(_))),
                "sprintf" => Str(self.format(&self.as_string(&x)?, &values[1..])?),
                "substr" => Str(units(&self.as_string(&x)?, self.cfg.bytes)
                    .skip((second() as usize).saturating_sub(1))
                    .take(values.get(2).map_or(usize::MAX, |v| v.num() as usize))
                    .collect::<ByteString>()
                    .0),
                "tolower" | "toupper" => Str(case(
                    &self.as_string(&x)?,
                    name == "toupper",
                    self.cfg.bytes,
                )),
                "index" => {
                    let (s, needle) = (self.as_string(&x)?, self.as_string(&values[1])?);
                    if needle.is_empty() {
                        Num(1.)
                    } else if !self.cfg.traditional && self.get("IGNORECASE").truth() {
                        let needle: Vec<_> = folded(&needle, self.cfg.bytes).collect();
                        let text: Vec<_> = folded(&s, self.cfg.bytes).collect();
                        Num(text
                            .windows(needle.len())
                            .position(|w| w == needle)
                            .map_or(0, |i| i + 1) as f64)
                    } else {
                        let found = s.windows(needle.len()).enumerate().find(|(i, w)| {
                            *w == needle
                                && (self.cfg.bytes
                                    || s.is_boundary(*i) && s.is_boundary(*i + needle.len()))
                        });
                        Num(
                            found.map_or(0, |(i, _)| units(&s[..i], self.cfg.bytes).count() + 1)
                                as f64,
                        )
                    }
                }
                "int" => {
                    if let Big(s) = x {
                        Big(s.split('.').next().unwrap_or("0").to_string())
                    } else {
                        Num(n.trunc())
                    }
                }
                "mkbool" => x.truth().into(),
                "dcgettext" => Str(self.as_string(&x)?),
                "sqrt" | "log" => {
                    if n < 0. {
                        eprintln!(
                            "{}: cmd. line:{}: warning: {name}: received negative argument {n}",
                            self.cfg.args[0].diagnostic(),
                            self.line
                        );
                    }
                    Num(if name == "sqrt" { n.sqrt() } else { n.ln() })
                }
                "sin" => Num(n.sin()),
                "cos" => Num(n.cos()),
                "exp" => Num(n.exp()),

                "atan2" => Num(n.atan2(second())),
                "strtonum" => {
                    let text = syntax(&x.text());
                    let s = text.trim_ascii_start();
                    let sign = if s.starts_with('-') { -1.0 } else { 1.0 };
                    let digits = s.trim_start_matches(['-', '+']);
                    let radix = if digits.starts_with("0x") || digits.starts_with("0X") {
                        16
                    } else {
                        8
                    };
                    if matches!(x, Str(_) | Input(_))
                        && digits.starts_with('0')
                        && !digits.contains(['.', 'e', 'E'])
                        && radix == 8
                        && !digits.contains(['8', '9'])
                    {
                        Num(sign * radix_number(digits, 8))
                    } else if radix == 16 && digits == s {
                        Num(sign * radix_number(&digits[2..], 16))
                    } else {
                        Num(n)
                    }
                }
                "srand" => {
                    let old = self.seed;
                    self.seed = if values.is_empty() {
                        now() as u64
                    } else {
                        n as u64
                    };
                    self.rng = self.seed.wrapping_add(1).wrapping_mul(6364136223846793005);
                    Num(old as f64)
                }
                "rand" => {
                    // A full-period affine recurrence with multiplier 1 mod 4
                    // and odd increment. Use only its upper 53 bits.
                    self.rng = self.rng.wrapping_mul(6364136223846793005).wrapping_add(1);
                    Num((self.rng >> 11) as f64 / (1u64 << 53) as f64)
                }
                "systime" => Num(now() as f64),
                "mktime" => Num(
                    mktime(&syntax(&x.text()), values.len() > 1 && second() != 0.0).unwrap_or(-1)
                        as f64,
                ),
                "strftime" => {
                    let fmt = if values.is_empty() {
                        if let Arr(a) = self.get("PROCINFO") {
                            a.borrow()
                                .get(b"strftime".as_slice())
                                .map(Value::text)
                                .unwrap_or_else(|| "%a %b %e %H:%M:%S %Z %Y".into())
                        } else {
                            "%a %b %e %H:%M:%S %Z %Y".into()
                        }
                    } else {
                        x.text()
                    };
                    let t = Timestamp::new(values.get(1).map_or_else(now, |v| v.num() as i64), 0)
                        .map_err(|_| "time out of range")?;
                    Str(raw(&zone(values.get(2).is_some_and(|v| v.num() != 0.0))
                        .format(t, &syntax(&fmt))
                        .map_err(|_| "invalid time format")?))
                }
                "compl" | "and" | "or" | "xor" | "lshift" | "rshift" => {
                    bits(name, &values, self.cfg.big)?
                }
                _ => return Err(format!("function `{name}' not defined").into()),
            })
        })
        .await
    }
}
impl Vm {
    pub(super) fn format(&self, fmt: &[u8], args: &[Value]) -> Res<Vec<u8>> {
        self.format_with(fmt, args, |v| self.as_string(v))
    }
    // Formatting CONVFMT itself must not recursively expand a %s.
    pub(super) fn format_with(
        &self,
        fmt: &[u8],
        args: &[Value],
        stringify: impl Fn(&Value) -> Res<Vec<u8>>,
    ) -> Res<Vec<u8>> {
        let mut out = Vec::new();
        let fmt = syntax(fmt);
        let mut input = fmt.as_str();
        let mut index = 0;
        let mut get = |pos: Option<usize>| {
            let i = pos.unwrap_or_else(|| {
                index += 1;
                index
            });
            i.checked_sub(1)
                .and_then(|i| args.get(i))
                .ok_or("not enough arguments to satisfy format string")
        };
        while let Some((prefix, rest)) = input.split_once('%') {
            out.extend(raw(prefix));
            input = rest;
            if let Some(rest) = input.strip_prefix('%') {
                out.push(b'%');
                input = rest;
                continue;
            }
            let position = positional(&mut input)?;
            let flags = input.trim_start_matches([' ', '-', '+', '0', '#', '\'']);
            let mut flags = input[..input.len() - flags.len()].to_owned();
            input = &input[flags.len()..];
            let mut size = |input: &mut &str, negative_width: bool| -> Res<Option<usize>> {
                let n = if let Some(rest) = input.strip_prefix('*') {
                    *input = rest;
                    let n = get(positional(input)?)?.num() as i64;
                    if n < 0 {
                        if !negative_width {
                            return Ok(None);
                        }
                        flags.push('-');
                    }
                    n.unsigned_abs() as usize
                } else {
                    let digits = input.trim_start_matches(|c: char| c.is_ascii_digit());
                    let n = &(*input)[..input.len() - digits.len()];
                    *input = digits;
                    if n.is_empty() {
                        0
                    } else {
                        n.parse().map_err(|_| "format width too large")?
                    }
                };
                if n > 1_000_000 {
                    return Err("format width too large".into());
                }
                Ok(Some(n))
            };
            let width = size(&mut input, true)?.unwrap_or(0);
            let precision = if let Some(rest) = input.strip_prefix('.') {
                input = rest;
                size(&mut input, false)?
            } else {
                None
            };
            input = input.trim_start_matches(['h', 'l', 'L', 'z', 'j', 't']);
            let kind = input.chars().next();
            if !kind.is_some_and(|c| "diouxXfFeEgGaAcs%".contains(c)) {
                // Unknown and incomplete directives are literal text. Leave
                // the next character for the outer scan and consume no value.
                out.push(b'%');
                out.extend(raw(&rest[..rest.len() - input.len()]));
                continue;
            }
            let kind = kind.unwrap();
            input = &input[kind.len_utf8()..];
            if kind == '%' {
                out.push(b'%');
                continue;
            }
            let value = get(position)?;
            match kind {
                'f' | 'F' if matches!(value, Big(_)) => {
                    let digits = precision.unwrap_or(6);
                    let text = fixed(&syntax(&value.text()), digits, &flags)?;
                    if flags.contains('-') {
                        out.extend_from_slice(format!("{text:<width$}").as_bytes())
                    } else if flags.contains('0') && width > text.len() {
                        let sign = usize::from(text.starts_with(['-', '+', ' ']));
                        out.extend_from_slice(&text.as_bytes()[..sign]);
                        out.extend(std::iter::repeat_n(b'0', width - text.len()));
                        out.extend_from_slice(&text.as_bytes()[sign..]);
                    } else {
                        out.extend_from_slice(format!("{text:>width$}").as_bytes())
                    }
                }
                'c' | 's' => {
                    let text = if kind == 'c' && value.numeric() {
                        let n = value.num() as i64 as u32;
                        if self.cfg.bytes {
                            vec![n as u8]
                        } else {
                            char::from_u32(n)
                                .map_or_else(|| vec![n as u8], |c| c.to_string().into_bytes())
                        }
                    } else {
                        let s = stringify(value)?;
                        let limit = if kind == 'c' {
                            1
                        } else {
                            precision.unwrap_or(usize::MAX)
                        };
                        if kind == 'c' && s.is_empty() {
                            vec![0]
                        } else {
                            units(&s, self.cfg.bytes)
                                .take(limit)
                                .collect::<ByteString>()
                                .0
                        }
                    };
                    let pad = width.saturating_sub(units(&text, self.cfg.bytes).count());
                    if !flags.contains('-') {
                        out.extend(std::iter::repeat_n(b' ', pad));
                    }
                    out.extend(text);
                    if flags.contains('-') {
                        out.extend(std::iter::repeat_n(b' ', pad));
                    }
                }
                _ => {
                    let prec = precision.map_or_else(String::new, |v| format!(".{v}"));
                    let width = if width == 0 {
                        String::new()
                    } else {
                        width.to_string()
                    };
                    let spec = format!("%{flags}{width}{prec}{kind}");
                    let num = if matches!(kind, 'd' | 'i' | 'u' | 'x' | 'X' | 'o') {
                        if let Big(s) = value {
                            s.split('.').next().unwrap_or("0").to_owned()
                        } else {
                            (value.num() as i128).to_string()
                        }
                    } else {
                        value.num().to_string()
                    };
                    if let Some(s) = bu_fmt::number(&spec, &num) {
                        out.extend_from_slice(s.as_bytes())
                    } else if matches!(kind, 'd' | 'i' | 'u') {
                        out.extend_from_slice(num.as_bytes())
                    } else {
                        return Err(format!("invalid format specifier {spec}").into());
                    }
                }
            }
        }
        out.extend(raw(input));
        Ok(out)
    }
}

// Round decimal digits directly, without crossing binary64 on the way to printf.
fn fixed(s: &str, places: usize, flags: &str) -> Res<String> {
    let raw = s.trim_start_matches(['-', '+']);
    let mut n = raw
        .parse::<bu_num::Number>()
        .map_err(|_| "invalid decimal")?;
    let frac = raw.split_once('.').map_or("", |(_, f)| f);
    if let Some((&first, tail)) = frac.as_bytes().get(places..).and_then(|t| t.split_first()) {
        let odd = raw
            .bytes()
            .filter(u8::is_ascii_digit)
            .take(raw.len() - frac.len() - 1 + places)
            .last()
            .is_some_and(|d| d % 2 == 1);
        if first > b'5' || (first == b'5' && (odd || tail.iter().any(|&d| d != b'0'))) {
            let unit = if places == 0 {
                "1".to_owned()
            } else {
                format!("0.{}1", "0".repeat(places - 1))
            };
            n = n.add(&unit.parse().map_err(|_| "invalid decimal")?);
        }
    }
    let rounded = n.rescale(places).to_string();
    let (whole, frac) = rounded.split_once('.').unwrap_or((&rounded, ""));
    let sign = if s.starts_with('-') {
        "-"
    } else if flags.contains('+') {
        "+"
    } else if flags.contains(' ') {
        " "
    } else {
        ""
    };
    let mut result = format!("{sign}{}", if whole.is_empty() { "0" } else { whole });
    if places > 0 || flags.contains('#') {
        result.push('.')
    }
    result.push_str(frac);
    result.extend(std::iter::repeat_n('0', places.saturating_sub(frac.len())));
    Ok(result)
}

fn positional(input: &mut &str) -> Res<Option<usize>> {
    let rest = input.trim_start_matches(|c: char| c.is_ascii_digit());
    if let Some(tail) = rest.strip_prefix('$') {
        let n = input[..input.len() - rest.len()]
            .parse()
            .map_err(|_| "invalid positional argument")?;
        *input = tail;
        Ok(Some(n))
    } else {
        Ok(None)
    }
}

fn radix_number(s: &str, base: u32) -> f64 {
    s.chars()
        .map_while(|c| c.to_digit(base))
        .fold(0.0, |n, d| n * f64::from(base) + f64::from(d))
}

fn replace(out: &mut Vec<u8>, s: &[u8], caps: &bu_regex::Captures, repl: &[u8], gensub: bool) {
    let mut chars = repl.iter().copied().peekable();
    while let Some(c) = chars.next() {
        let group = match c {
            b'&' => 0,
            b'\\' => match chars.peek().copied() {
                Some(d) if gensub && d.is_ascii_digit() => {
                    chars.next();
                    (d - b'0') as usize
                }
                Some(d) if gensub || d == b'&' || d == b'\\' => {
                    chars.next();
                    out.push(d);
                    continue;
                }
                _ => {
                    out.push(c);
                    continue;
                }
            },
            _ => {
                out.push(c);
                continue;
            }
        };
        if let Some(Some(span)) = caps.get(group) {
            out.extend_from_slice(&s[span.clone()]);
        }
    }
}

fn bits(name: &str, values: &[Value], big: bool) -> Res<Value> {
    if values.iter().any(|v| v.num() < 0.0) {
        return Err(format!("{name}: negative values are not allowed").into());
    }
    let shift = values.get(1).map_or(0, |v| v.num() as usize);
    if big {
        use bu_num::Number;
        let binary = |v: &Value| -> Res<Vec<u8>> {
            let raw = match v {
                Big(s) => s.clone(),
                _ => format!("{:.0}", v.num().trunc()),
            };
            let n = raw.parse::<Number>().map_err(|_| "invalid integer")?;
            Ok(n.rescale(0)
                .bc(2, 0)
                .map_err(|_| "invalid integer")?
                .bytes()
                .rev()
                .collect())
        };
        let mut digits = binary(&values[0])?;
        match name {
            "compl" => {
                let one = "1".parse::<Number>().map_err(|_| "invalid integer")?;
                let n = Number::from_bc(
                    &digits.into_iter().rev().map(char::from).collect::<String>(),
                    2,
                )
                .map_err(|_| "invalid integer")?;
                return Ok(Big(format!("-{}", n.add(&one))));
            }
            "lshift" => {
                if shift > 1_000_000 {
                    return Err("shift count too large".into());
                }
                digits.splice(0..0, std::iter::repeat_n(b'0', shift));
            }
            "rshift" => {
                digits.drain(..shift.min(digits.len()));
            }
            _ => {
                for v in &values[1..] {
                    let rhs = binary(v)?;
                    digits.resize(digits.len().max(rhs.len()), b'0');
                    for (i, x) in digits.iter_mut().enumerate() {
                        let y = rhs.get(i).copied().unwrap_or(b'0');
                        *x = match name {
                            "and" => *x & y,
                            "or" => *x | y,
                            _ => b'0' + (*x ^ y),
                        };
                    }
                }
            }
        }
        if digits.is_empty() {
            return Ok(Big("0".into()));
        }
        let s = digits.into_iter().rev().map(char::from).collect::<String>();
        return Ok(Big(Number::from_bc(&s, 2)
            .map_err(|_| "invalid integer")?
            .to_string()));
    }
    let first = values[0].num() as u64;
    let mut n = match name {
        "compl" => !first,
        "lshift" if shift < 64 => first << shift,
        "rshift" if shift < 64 => first >> shift,
        "lshift" | "rshift" => 0,
        _ => values[1..].iter().fold(first, |x, v| {
            let y = v.num() as u64;
            match name {
                "and" => x & y,
                "or" => x | y,
                _ => x ^ y,
            }
        }),
    };
    // gawk strips high bits until the unsigned result is exact in binary64.
    while u128::from(n) != (n as f64) as u128 {
        n ^= 1u64 << (63 - n.leading_zeros());
    }
    Ok(Num(n as f64))
}
