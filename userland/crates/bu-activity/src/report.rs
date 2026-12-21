//! Live and archived sar observations share the same rate calculations.
use super::*;
use history::Record;
#[derive(Clone)]
struct Row {
    kind: &'static str,
    label: Vec<u8>,
    columns: &'static str,
    values: Vec<f64>,
}
type Map = BTreeMap<Vec<u8>, Vec<u64>>;
fn counters(data: &[u8]) -> Map {
    lines(data)
        .filter_map(|line| {
            let mut it = words(line);
            let k = it.next()?;
            Some((
                k.strip_suffix(b":").unwrap_or(k).to_vec(),
                it.map_while(|s| parse(s).ok()).collect(),
            ))
        })
        .collect()
}
fn get(m: &Map, k: &[u8], i: usize) -> u64 {
    m.get(k).and_then(|v| v.get(i)).copied().unwrap_or_default()
}
fn elapsed(r: &Record) -> Result<f64> {
    let t = parse::<f64>(words(r.get(b"uptime")).next().ok_or_else(invalid)?)?;
    if t.is_finite() && t > 0. {
        Ok(t)
    } else {
        Err(invalid())
    }
}
fn cpu_match(filter: Option<&[u8]>, id: &[u8]) -> Result<bool> {
    let Some(f) = filter else {
        return Ok(id.is_empty());
    };
    if f == b"ALL" {
        return Ok(true);
    }
    let mut found = false;
    for s in f.split(|&b| b == b',') {
        let mut parts = s.split(|&b| b == b'-');
        let a = parse::<u32>(parts.next().ok_or_else(bad)?)?;
        let b = parts.next().map(parse).transpose()?.unwrap_or(a);
        if a > b || parts.next().is_some() {
            return Err(bad());
        }
        found |= !id.is_empty() && (a..=b).contains(&parse(id)?)
    }
    Ok(found)
}
fn rows(o: &Args, prev: &Record, r: &Record, dt: f64) -> Result<Vec<Row>> {
    let mut out = vec![];
    let mut add = |kind, label: &[u8], columns, values| {
        out.push(Row {
            kind,
            label: label.to_vec(),
            columns,
            values,
        })
    };
    let all = o.has(b'A');
    let a = counters(prev.get(b"stat"));
    let b = counters(r.get(b"stat"));
    let rate =
        |a: &Map, b: &Map, k: &[u8], i| get(b, k, i).saturating_sub(get(a, k, i)) as f64 / dt;
    if all || o.has(b'u') || !o.flags.iter().any(|c| b"rdwbqSWBIn".contains(c)) {
        for (k, v) in &b {
            let Some(id) = k.strip_prefix(b"cpu") else {
                continue;
            };
            if !cpu_match(
                o.value(b'P').or_else(|| all.then_some(b"ALL".as_slice())),
                id,
            )? {
                continue;
            }
            if v.len() < 4 {
                return Err(invalid());
            }
            let ticks = cpu(array(v), a.get(k).map_or([0; 10], |x| array(x)));
            let id = if id.is_empty() { b"all".as_slice() } else { id };
            if all || o.value(b'u').is_some() {
                add(
                    "CPU",
                    id,
                    "%usr %nice %sys %iowait %irq %soft %steal %guest %gnice %idle",
                    ticks.to_vec(),
                )
            } else {
                add(
                    "CPU",
                    id,
                    "%user %nice %system %iowait %steal %idle",
                    compact(ticks).to_vec(),
                )
            }
        }
    }
    if all || o.has(b'w') {
        add(
            "tasks",
            b"",
            "proc/s cswch/s",
            vec![rate(&a, &b, b"processes", 0), rate(&a, &b, b"ctxt", 0)],
        )
    }
    if all || o.has(b'I') {
        if o.includes(b'K', b"sum") {
            add("intr", b"sum", "intr/s", vec![rate(&a, &b, b"intr", 0)])
        }
        if all || o.value(b'I') == Some(b"ALL") {
            let old = counters(prev.get(b"interrupts"));
            for (irq, v) in counters(r.get(b"interrupts")) {
                if !v.is_empty() && o.includes(b'K', &irq) {
                    let sum = (0..v.len())
                        .map(|i| v[i].saturating_sub(get(&old, &irq, i)) as f64)
                        .sum::<f64>();
                    add("intr", &irq, "intr/s", vec![sum / dt])
                }
            }
        }
    }
    if all || o.has(b'q') {
        let v: Vec<_> = words(r.get(b"loadavg")).collect();
        if v.len() >= 4 {
            let mut q = v[3].split(|&b| b == b'/');
            let mut vals = q.by_ref().map(parse).collect::<Result<Vec<f64>>>()?;
            if vals.len() != 2 {
                return Err(invalid());
            }
            for part in &v[..3] {
                vals.push(parse(part)?)
            }
            vals.push(get(&b, b"procs_blocked", 0) as f64);
            add(
                "queue",
                b"",
                "runq-sz plist-sz ldavg-1 ldavg-5 ldavg-15 blocked",
                vals,
            )
        }
    }
    if all || o.has(b'r') || o.has(b'S') {
        let m = counters(r.get(b"meminfo"));
        let mem = |k: &[u8]| get(&m, k, 0) as f64;
        if all || o.has(b'r') {
            let total = mem(b"MemTotal");
            let free = mem(b"MemFree");
            let cache = mem(b"Cached");
            let buf = mem(b"Buffers");
            let used = (total - free - cache - buf - mem(b"Slab")).max(0.);
            let commit = mem(b"Committed_AS");
            add("memory",b"","kbmemfree kbavail kbmemused %memused kbbuffers kbcached kbcommit %commit kbactive kbinact kbdirty",
 vec![free,mem(b"MemAvailable"),used,ratio(used*100.,total),buf,cache,commit,ratio(commit*100.,total+mem(b"SwapTotal")),mem(b"Active"),mem(b"Inactive"),mem(b"Dirty")])
        }
        if all || o.has(b'S') {
            let total = mem(b"SwapTotal");
            let free = mem(b"SwapFree");
            let used = total - free;
            let cache = mem(b"SwapCached");
            add(
                "swap",
                b"",
                "kbswpfree kbswpused %swpused kbswpcad %swpcad",
                vec![
                    free,
                    used,
                    ratio(used * 100., total),
                    cache,
                    ratio(cache * 100., used),
                ],
            )
        }
    }
    if all || o.has(b'B') || o.has(b'W') {
        let x = counters(prev.get(b"vmstat"));
        let y = counters(r.get(b"vmstat"));
        let vm = |k: &[u8]| rate(&x, &y, k, 0);
        if all || o.has(b'B') {
            add(
                "paging",
                b"",
                "pgpgin/s pgpgout/s fault/s majflt/s pgfree/s",
                vec![
                    vm(b"pgpgin"),
                    vm(b"pgpgout"),
                    vm(b"pgfault"),
                    vm(b"pgmajfault"),
                    vm(b"pgfree"),
                ],
            )
        }
        if all || o.has(b'W') {
            add(
                "swap-pages",
                b"",
                "pswpin/s pswpout/s",
                vec![vm(b"pswpin"), vm(b"pswpout")],
            )
        }
    }
    if all || o.has(b'd') || o.has(b'b') {
        let old = disks(prev.get(b"diskstats"))?;
        let mut total = [0.; 7];
        for (name, values) in disks(r.get(b"diskstats"))? {
            let d = delta(values, old.get(&name).copied().unwrap_or_default());
            let [tps, rd, wr, dc] = rates(&d, dt, 2.);
            for (v, n) in total.iter_mut().zip([
                tps,
                d[0] as f64 / dt,
                d[4] as f64 / dt,
                d[11] as f64 / dt,
                rd * 2.,
                wr * 2.,
                dc * 2.,
            ]) {
                *v += n
            }
            if (all || o.has(b'd')) && o.includes(b'D', &name) && (!o.has(b'z') || tps > 0.) {
                add(
                    "DEV",
                    &name,
                    "tps rkB/s wkB/s dkB/s areq-sz aqu-sz await %util",
                    vec![
                        tps,
                        rd,
                        wr,
                        dc,
                        ratio(rd + wr + dc, tps),
                        d[10] as f64 / dt / 1000.,
                        ratio(d[3] as f64 + d[7] as f64 + d[14] as f64, tps * dt),
                        d[9] as f64 / dt / 10.,
                    ],
                )
            }
        }
        if all || o.has(b'b') {
            add(
                "io",
                b"",
                "tps rtps wtps dtps bread/s bwrtn/s bdscd/s",
                total.to_vec(),
            )
        }
    }
    if all || o.has(b'n') {
        let x = counters(prev.get(b"net/dev"));
        let y = counters(r.get(b"net/dev"));
        for (k, v) in &y {
            if v.len() >= 16 && o.includes(b'N', k) {
                let net = |i| rate(&x, &y, k, i);
                add(
                    "IFACE",
                    k,
                    "rxpck/s txpck/s rxkB/s txkB/s rxcmp/s txcmp/s rxmcst/s",
                    vec![
                        net(1),
                        net(9),
                        net(0) / 1024.,
                        net(8) / 1024.,
                        net(6),
                        net(15),
                        net(7),
                    ],
                )
            }
        }
    }
    Ok(out)
}
fn escape(w: &mut impl Write, data: &[u8], xml: bool) -> Result<()> {
    for &b in data {
        match b {
            b'&' if xml => write!(w, "&amp;")?,
            b'<' if xml => write!(w, "&lt;")?,
            b'"' if xml => write!(w, "&quot;")?,
            b'"' | b'\\' if !xml => w.write_all(&[b'\\', b])?,
            0..=31 if !xml => write!(w, "\\u{b:04x}")?,
            _ => w.write_all(&[b])?,
        }
    }
    Ok(())
}
fn precision(key: &str, dec: usize) -> usize {
    if key.starts_with("kb") || matches!(key, "runq-sz" | "plist-sz" | "blocked") {
        0
    } else {
        dec
    }
}

fn structured(
    w: &mut impl Write,
    rows: &[Row],
    time: &str,
    dt: f64,
    xml: bool,
    dec: usize,
    tz: &str,
) -> Result<()> {
    let (date, clock) = time.split_once(' ').ok_or_else(invalid)?;
    if xml {
        write!(
            w,
            r#"<timestamp date="{date}" time="{clock}" tz="{tz}" interval="{dt:.0}">"#
        )?;
    } else {
        write!(
            w,
            r#"{{"timestamp":{{"date":"{date}","time":"{clock}","tz":"{tz}","interval":{dt:.0}}}"#
        )?;
    }
    let group = |row: &Row| match row.kind {
        "CPU" => "cpu-load",
        "swap" => "memory",
        "tasks" => "process-and-context-switch",
        "DEV" => "disk",
        "IFACE" => "net-dev",
        other => other,
    };
    for block in rows.chunk_by(|a, b| group(a) == group(b)) {
        let name = group(&block[0]);
        let list = !block[0].label.is_empty();
        let memory = name == "memory";
        if xml {
            write!(w, "<{name}")?;
            if memory {
                write!(w, " unit=\"kB\">")?;
            }
            if list {
                write!(w, ">")?;
            }
        } else {
            write!(w, ",\"{name}\":{}", if list { "[" } else { "{" })?;
        }
        for (i, row) in block.iter().enumerate() {
            let (element, id) = match row.kind {
                "CPU" => ("cpu", if xml { "number" } else { "cpu" }),
                "DEV" => ("disk-device", "disk-device"),
                "IFACE" => ("net-dev", "iface"),
                _ => ("irq", "intr"),
            };
            if list {
                if xml {
                    write!(w, "<{element} {id}=\"")?;
                } else {
                    if i > 0 {
                        write!(w, ",")?;
                    }
                    write!(w, "{{\"{id}\":\"")?;
                }
                escape(w, &row.label, xml)?;
                write!(w, "\"")?;
            }
            for (j, (key, v)) in row.columns.split_whitespace().zip(&row.values).enumerate() {
                let digits = precision(key, dec);
                let mut field = key
                    .trim_start_matches("kb")
                    .trim_start_matches('%')
                    .trim_end_matches("/s")
                    .to_string();
                if field == "inact" {
                    field.push_str("ive");
                }
                if key.starts_with('%') && row.kind != "CPU" {
                    field.push_str("-percent");
                }
                if xml && memory {
                    write!(w, "<{field}>{v:.digits$}</{field}>")?;
                } else if xml {
                    write!(w, " {field}=\"{v:.digits$}\"")?;
                } else {
                    if list || i + j > 0 {
                        write!(w, ",")?;
                    }
                    write!(w, "\"{field}\":{v:.digits$}")?;
                }
            }
            if list {
                w.write_all(if xml { b"/>" } else { b"}" })?;
            }
        }
        if xml && (list || memory) {
            write!(w, "</{name}>")?;
        } else if xml {
            write!(w, "/>")?;
        } else {
            w.write_all(if list { b"]" } else { b"}" })?;
        }
    }
    w.write_all(if xml { b"</timestamp>" } else { b"}" })
}

struct Printer<'a, W> {
    w: &'a mut W,
    format: u8,
    options: &'a Args,
    first: bool,
    /// The activity of the last row shown; a new one starts with a heading.
    last: &'static str,
    gauges: BTreeMap<&'static str, (Vec<f64>, u64)>,
    recorded: Option<System>,
}
impl<'a, W: Write> Printer<'a, W> {
    fn new(w: &'a mut W, format: u8, options: &'a Args) -> Self {
        Self {
            w,
            format,
            options,
            first: true,
            last: "",
            gauges: BTreeMap::new(),
            recorded: None,
        }
    }
    /// The system that recorded the latest sample. Restart and comment
    /// records do not name one, and a file with no recorded system names
    /// this one.
    fn system(&mut self, r: &Record) -> Result<System> {
        if let Some(s) = r.system() {
            self.recorded = Some(s)
        }
        self.recorded.clone().map_or_else(live_system, Ok)
    }
    fn clock(&self, time: u64) -> Result<String> {
        if self.options.has(b'U') && !matches!(self.format, b'j' | b'x') {
            Ok(time.to_string())
        } else if self.format != 0 && !self.options.has(b'T') {
            bu_time::Zone::utc()
                .format(
                    bu_time::Timestamp::new(time.try_into().map_err(|_| invalid())?, 0)
                        .map_err(|_| invalid())?,
                    "%Y-%m-%d %T",
                )
                .map_err(|_| invalid())
        } else {
            stamp(
                time,
                if self.format == 0 {
                    "%T"
                } else {
                    "%Y-%m-%d %T"
                },
            )
        }
    }
    /// The database formats mark UTC times unless -U or -T is given.
    fn zone(&self) -> &'static str {
        if self.options.has(b'U') || self.options.has(b'T') {
            ""
        } else {
            " UTC"
        }
    }
    /// A restart or comment line among the rows of a text or database report.
    fn note(&mut self, r: &Record, text: &[u8]) -> Result<()> {
        let time = self.clock(r.time)?;
        if self.format == 0 {
            write!(self.w, "{time:<11}  ")?;
        } else {
            let [_, host, _, _] = self.system(r)?;
            let sep = if self.format == b'd' { ";" } else { "\t" };
            self.w.write_all(&host)?;
            write!(self.w, "{sep}-1{sep}{time}{}{sep}", self.zone())?;
        }
        self.w.write_all(text)?;
        writeln!(self.w)
    }
    /// A restart line, with a CPU count only when one was recorded.
    fn restart(&mut self, r: &Record, cpus: Option<usize>) -> Result<()> {
        let (text, gap) = if self.format == 0 {
            ("LINUX RESTART", "\n")
        } else {
            ("LINUX-RESTART", "")
        };
        write!(self.w, "{gap}")?;
        let count = cpus.map_or_else(String::new, |n| format!("\t({n} CPU)"));
        self.note(r, format!("{text}{count}").as_bytes())
    }
    fn start(&mut self) -> Result<()> {
        match self.format {
            b'j' => write!(self.w, "{{\"sysstat\":{{\"hosts\":[{{\"statistics\":["),
            b'x' => writeln!(
                self.w,
                "<sysstat xmlns=\"https://sysstat.github.io\"><host><statistics>"
            ),
            _ => Ok(()),
        }
    }
    fn finish(&mut self, events: &[(u64, Vec<u8>)]) -> Result<()> {
        match self.format {
            b'j' if !events.is_empty() => {
                write!(self.w, "],\"events\":[")?;
                for (i, (time, event)) in events.iter().enumerate() {
                    if i > 0 {
                        write!(self.w, ",")?
                    }
                    write!(self.w, "{{\"timestamp\":{time},\"name\":\"")?;
                    escape(self.w, event, false)?;
                    write!(self.w, "\"}}")?;
                }
                writeln!(self.w, "]}}]}}}}")
            }
            b'j' => writeln!(self.w, "]}}]}}}}"),
            b'x' => {
                write!(self.w, "</statistics>")?;
                for (time, event) in events {
                    write!(self.w, "<event timestamp=\"{time}\">")?;
                    escape(self.w, event, true)?;
                    write!(self.w, "</event>")?;
                }
                writeln!(self.w, "</host></sysstat>")
            }
            _ => Ok(()),
        }
    }
    /// Rows for the interval from `start` to sample `r`. A text heading
    /// carries the interval's start time.
    fn show(
        &mut self,
        r: &Record,
        start: u64,
        dt: f64,
        rows: Vec<Row>,
        average: bool,
    ) -> Result<()> {
        let host = if matches!(self.format, b'd' | b'p') {
            let [_, host, _, _] = self.system(r)?;
            host
        } else {
            Vec::new()
        };
        let time = if average {
            "Average:".into()
        } else {
            self.clock(r.time)?
        };
        let head = if average || self.format != 0 {
            String::new()
        } else {
            self.clock(start)?
        };
        let zone = self.zone();
        let w = &mut self.w;
        let dec = self.options.dec;
        if matches!(self.format, b'j' | b'x') {
            if !self.first && self.format == b'j' {
                write!(w, ",")?;
            }
            self.first = false;
            let tz = if self.options.has(b'T') { "" } else { "UTC" };
            return structured(w, &rows, &time, dt, self.format == b'x', dec, tz);
        }
        for mut row in rows {
            if self.format == 0 && matches!(row.kind, "memory" | "swap" | "queue") {
                let (sums, count) = self
                    .gauges
                    .entry(row.kind)
                    .or_insert_with(|| (vec![0.; row.values.len()], 0));
                if average {
                    for (value, sum) in row.values.iter_mut().zip(sums) {
                        *value = *sum / *count as f64;
                    }
                } else {
                    *count += 1;
                    for (sum, value) in sums.iter_mut().zip(&row.values) {
                        *sum += value;
                    }
                }
            }
            let kind = row.kind;
            let label = &row.label;
            let fields = row.columns.split_whitespace().zip(row.values);
            match self.format {
                b'J' => {
                    write!(
                        w,
                        "{{\"timestamp\":\"{time}\",\"type\":\"{kind}\",\"name\":\""
                    )?;
                    escape(w, label, false)?;
                    write!(w, "\"")?;
                    for (key, v) in fields {
                        write!(w, ",\"{key}\":{v:.dec$}")?;
                    }
                    writeln!(w, "}}")?;
                }
                b'd' => {
                    if self.last != kind {
                        write!(w, "# hostname;interval;timestamp")?;
                        if !label.is_empty() {
                            write!(w, ";{kind}")?;
                        }
                        writeln!(w, ";{}", row.columns.replace(' ', ";"))?;
                    }
                    w.write_all(&host)?;
                    write!(w, ";{dt:.0};{time}{zone}")?;
                    if !label.is_empty() {
                        write!(w, ";")?;
                        w.write_all(if kind == "CPU" && label == b"all" {
                            b"-1"
                        } else {
                            label
                        })?;
                    }
                    for (key, v) in fields {
                        let digits = precision(key, dec);
                        write!(w, ";{v:.digits$}")?;
                    }
                    writeln!(w)?
                }
                b'p' => {
                    for (key, v) in fields {
                        w.write_all(&host)?;
                        write!(w, "\t{dt:.0}\t{time}{zone}\t")?;
                        w.write_all(if label.is_empty() { b"-" } else { label })?;
                        let digits = precision(key, dec);
                        writeln!(w, "\t{key}\t{v:.digits$}")?
                    }
                }
                _ => {
                    // Device names take a wider column than the others.
                    let width = if kind == "DEV" { 10 } else { 8 };
                    if self.last != kind {
                        write!(w, "\n{:<11}", if average { &time } else { &head })?;
                        if !label.is_empty() {
                            write!(w, "{kind:>width$}")?
                        }
                        for key in row.columns.split_whitespace() {
                            write!(w, " {key:>9}")?
                        }
                        writeln!(w)?
                    }
                    write!(w, "{time:<11}")?;
                    if !label.is_empty() {
                        write!(w, "{:pad$}", "", pad = width.saturating_sub(label.len()))?;
                        w.write_all(label)?
                    }
                    for (key, v) in fields {
                        let digits = precision(key, dec);
                        write!(w, " {v:9.digits$}")?
                    }
                    writeln!(w)?
                }
            }
            self.last = kind;
            self.first = false;
        }
        w.flush()
    }
}
fn source(o: &Args, now: u64) -> Result<PathBuf> {
    let now = now
        .checked_sub(u64::from(o.days.unwrap_or(0)) * 86400)
        .ok_or_else(bad)?;
    let path = o
        .value(b'f')
        .map(|v| PathBuf::from(OsStr::from_bytes(v)))
        .or_else(|| o.operands.first().map(PathBuf::from))
        .unwrap_or_else(history::dir);
    if path.is_dir() || o.value(b'f').is_none() && o.operands.is_empty() {
        let long = history::daily(&path, now, true)?;
        let short = history::daily(&path, now, false)?;
        if long.exists()
            && (!short.exists() || long.metadata()?.modified()? > short.metadata()?.modified()?)
        {
            return Ok(long);
        }
        return Ok(short);
    }
    Ok(path)
}
fn cpus(r: &Record) -> usize {
    lines(r.get(b"stat"))
        .filter(|l| l.starts_with(b"cpu"))
        .count()
        .saturating_sub(1)
}
/// A replayed interval, or a comment among them.
enum Entry {
    Interval {
        r: Record,
        start: u64,
        dt: f64,
        rows: Vec<Row>,
    },
    Comment(Record, Vec<u8>),
}
/// Text and the database formats show the samples between two restarts
/// activity by activity: each activity under its own heading, its comments
/// among its rows, and in text its own average over the whole span.
fn flush(
    o: &Args,
    printer: &mut Printer<'_, impl Write>,
    segment: &mut Vec<Entry>,
    span: Option<(&Record, &Record)>,
) -> Result<()> {
    let mut kinds: Vec<&'static str> = vec![];
    for entry in segment.iter() {
        if let Entry::Interval { rows, .. } = entry {
            for row in rows {
                if !kinds.contains(&row.kind) {
                    kinds.push(row.kind)
                }
            }
        }
    }
    if kinds.is_empty() {
        for entry in segment.iter() {
            if let Entry::Comment(r, text) = entry {
                printer.note(r, text)?
            }
        }
    }
    let average = match span {
        Some((first, last)) if printer.format == 0 => {
            let dt = elapsed(last)? - elapsed(first)?;
            Some((first, last, dt, rows(o, first, last, dt)?))
        }
        _ => None,
    };
    for kind in kinds {
        printer.last = "";
        for entry in segment.iter() {
            match entry {
                Entry::Interval { r, start, dt, rows } => {
                    let mine = rows.iter().filter(|x| x.kind == kind).cloned().collect();
                    printer.show(r, *start, *dt, mine, false)?
                }
                Entry::Comment(r, text) => printer.note(r, text)?,
            }
        }
        if let Some((first, last, dt, rows)) = &average {
            let mine = rows.iter().filter(|x| x.kind == kind).cloned().collect();
            printer.show(last, first.time, *dt, mine, true)?
        }
    }
    printer.gauges.clear();
    segment.clear();
    Ok(())
}
fn playback(o: &Args, path: &Path, printer: &mut Printer<'_, impl Write>) -> Result<()> {
    let mut file = history::open(path)?;
    let mut prev: Option<Record> = None;
    let mut baseline: Option<Record> = None;
    let mut remaining = o.numbers.get(1).copied().unwrap_or(u32::MAX);
    let spacing = o
        .value(b'i')
        .map(parse::<u64>)
        .transpose()?
        .unwrap_or(o.interval() as u64);
    let grouped = matches!(printer.format, 0 | b'd' | b'p');
    let mut headed = false;
    let mut segment = Vec::new();
    // A restart line names the CPU count its record holds. Restarts written
    // before they held one take the count of the sample after them, if any.
    let mut restart: Option<Record> = None;
    let mut events = Vec::new();
    printer.start()?;
    while let Some(r) = Record::read(&mut file)? {
        let restarted = r.is_restart();
        if restarted || r.fields.contains_key(b"comment".as_slice()) {
            if restarted {
                if grouped {
                    // The header comes before the first line printed. A
                    // restart without its own count leaves the header to the
                    // next sample unless other lines are waiting to print.
                    let first = restart.as_ref().unwrap_or(&r);
                    if first.cpus().is_some() || restart.is_some() || !segment.is_empty() {
                        heading(printer, &mut headed, first, first.cpus())?;
                    }
                    flush(
                        o,
                        printer,
                        &mut segment,
                        baseline.as_ref().zip(prev.as_ref()),
                    )?;
                    if let Some(old) = restart.take() {
                        printer.restart(&old, old.cpus())?
                    }
                    restart = Some(r);
                    baseline = None;
                    prev = None;
                    continue;
                }
                printer.gauges.clear();
                baseline = None;
                prev = None
            }
            if restarted || o.has(b'C') {
                let label = if restarted {
                    b"LINUX RESTART".to_vec()
                } else {
                    r.get(b"comment").to_vec()
                };
                if grouped {
                    segment.push(Entry::Comment(r, [b"COM ".as_slice(), &label].concat()));
                } else if matches!(printer.format, b'j' | b'x') {
                    events.push((r.time, label));
                } else {
                    printer.show(
                        &r,
                        r.time,
                        0.,
                        vec![Row {
                            kind: "event",
                            label,
                            columns: "",
                            values: vec![],
                        }],
                        false,
                    )?
                }
            }
            continue;
        }
        let count = cpus(&r);
        heading(printer, &mut headed, &r, Some(count))?;
        if let Some(old) = restart.take() {
            printer.restart(&old, old.cpus().or(Some(count)))?
        }
        let time = stamp(r.time, "%T")?;
        if time.as_bytes() < o.value(b's').unwrap_or(b"00:00:00")
            || time.as_bytes() > o.value(b'e').unwrap_or(b"23:59:59")
        {
            continue;
        }
        if let Some(ref old) = prev {
            let dt = elapsed(&r)? - elapsed(old)?;
            if dt > 0. && dt + 0.5 < spacing as f64 {
                continue;
            }
            if dt > 0. {
                let rows = rows(o, old, &r, dt)?;
                if grouped {
                    segment.push(Entry::Interval {
                        r: r.clone(),
                        start: old.time,
                        dt,
                        rows,
                    })
                } else {
                    printer.show(&r, old.time, dt, rows, false)?
                }
                if baseline.is_none() {
                    baseline = prev.take()
                }
                prev = Some(r);
                remaining -= 1;
                if remaining == 0 {
                    break;
                }
                continue;
            } else if grouped {
                flush(
                    o,
                    printer,
                    &mut segment,
                    baseline.as_ref().zip(prev.as_ref()),
                )?;
                baseline = None;
            } else {
                printer.gauges.clear();
                baseline = None;
            }
        }
        prev = Some(r)
    }
    if grouped {
        if let Some(old) = &restart {
            heading(printer, &mut headed, old, old.cpus())?;
        }
        flush(
            o,
            printer,
            &mut segment,
            baseline.as_ref().zip(prev.as_ref()),
        )?;
        if let Some(old) = restart.take() {
            printer.restart(&old, old.cpus())?
        }
    }
    printer.finish(&events)
}
/// The text report's system line, once, before its first row or restart.
fn heading(
    printer: &mut Printer<'_, impl Write>,
    headed: &mut bool,
    r: &Record,
    cpus: Option<usize>,
) -> Result<()> {
    if !*headed && printer.format == 0 {
        let system = printer.system(r)?;
        header(printer.w, r.time, cpus, &system)?;
        *headed = true
    }
    Ok(())
}
fn summarize(o: &Args, path: &Path, now: u64) -> Result<()> {
    // A day with no activity file leaves sa2 no samples to summarize: it
    // then writes no report and succeeds, as the reference does.
    if !path.try_exists()? {
        return Ok(());
    }
    let dir = history::dir();
    let mut buf = vec![];
    playback(o, path, &mut Printer::new(&mut buf, 0, o))?;
    let long = path.file_name().is_some_and(|s| s.as_bytes().len() == 10);
    let report = dir.join(stamp(now, if long { "sar%Y%m%d" } else { "sar%d" })?);
    let tmp = dir.join(format!(".sar-{}", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&tmp)?;
    let written = file.write_all(&buf).and_then(|_| fs::rename(&tmp, report));
    if written.is_err() {
        let _ = fs::remove_file(tmp);
    }
    written?;
    let days = env::var("HISTORY")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(7);
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(suffix) = name.as_bytes().strip_prefix(b"sar") else {
            continue;
        };
        if !matches!(suffix.len(), 2 | 8)
            || !suffix.iter().all(u8::is_ascii_digit)
            || !entry.file_type()?.is_file()
        {
            continue;
        }
        if entry
            .metadata()?
            .modified()?
            .elapsed()
            .is_ok_and(|age| age.as_secs() / 86400 > days)
        {
            fs::remove_file(entry.path())?
        }
    }
    Ok(())
}
pub(super) fn run(name: &str, o: &Args, w: &mut impl Write) -> Result<()> {
    let now = seconds()?;
    if o.operands.len() > usize::from(name == "sadf") || o.has(b'f') && o.has(b'o') {
        return Err(bad());
    }
    if name == "sa2" {
        return summarize(o, &source(o, now)?, now);
    }
    if name == "sadf" || o.has(b'f') || o.days.is_some() || o.numbers.is_empty() {
        let path = source(o, now)?;
        let fmt = if name == "sadf" {
            o.format.unwrap_or(b'p')
        } else {
            0
        };
        return playback(o, &path, &mut Printer::new(w, fmt, o));
    }
    let save = |r: &Record| -> Result<()> {
        if o.has(b'o') {
            let path = o
                .value(b'o')
                .map(|v| PathBuf::from(OsStr::from_bytes(v)))
                .unwrap_or_else(history::dir);
            let daily = path.is_dir();
            let path = if daily {
                history::daily(&path, r.time, false)?
            } else {
                path
            };
            history::append(&path, daily, r.time, o, 15, |_| {
                Ok(Record {
                    time: r.time,
                    fields: r.fields.clone(),
                })
            })?
        }
        Ok(())
    };
    let first = Record::sample(15)?;
    header(
        w,
        now,
        lines(first.get(b"stat"))
            .filter(|l| l.starts_with(b"cpu"))
            .count()
            .saturating_sub(1),
        &first.system().map_or_else(live_system, Ok)?,
    )?;
    save(&first)?;
    let mut print = Printer::new(w, 0, o);
    if o.interval() == 0 {
        let dt = elapsed(&first)?;
        return print.show(
            &first,
            first.time,
            dt,
            rows(o, &Record::new(0), &first, dt)?,
            false,
        );
    }
    let mut prev = None;
    for _ in 0..o.count() {
        wait(o.interval())?;
        let r = Record::sample(15)?;
        save(&r)?;
        let old = prev.as_ref().unwrap_or(&first);
        let dt = elapsed(&r)? - elapsed(old)?;
        if dt <= 0. {
            return Err(invalid());
        }
        print.show(&r, old.time, dt, rows(o, old, &r, dt)?, false)?;
        prev = Some(r)
    }
    if let Some(r) = prev {
        let dt = elapsed(&r)? - elapsed(&first)?;
        print.show(&r, first.time, dt, rows(o, &first, &r, dt)?, true)?
    }
    Ok(())
}
