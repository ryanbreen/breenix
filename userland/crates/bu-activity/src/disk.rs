use super::*;
use std::time::Instant;

fn read(o: &Args, p: &Proc) -> Result<Disks> {
    let dir = o
        .value(b'f')
        .map(|v| PathBuf::from(OsStr::from_bytes(v)))
        .unwrap_or_else(|| p.procfs());
    let mut result = directory(&dir)?;
    if let Some(extra) = o.value(b'+') {
        result.extend(directory(Path::new(OsStr::from_bytes(extra)))?)
    }
    Ok(result)
}
fn directory(dir: &Path) -> Result<Disks> {
    if dir.join("diskstats").exists() {
        return disks(&fs::read(dir.join("diskstats"))?);
    }
    let mut map = Disks::new();
    let block = dir.join("block");
    for item in fs::read_dir(if block.is_dir() { &block } else { dir })? {
        let item = item?;
        let path = item.path().join("stat");
        if !path.is_file() {
            continue;
        }
        let data = fs::read(path)?;
        let v = words(&data).map(parse).collect::<Result<Vec<u64>>>()?;
        if v.len() < 11 {
            return Err(invalid());
        }
        map.insert(item.file_name().as_bytes().to_vec(), array(&v));
    }
    Ok(map)
}
fn partition(name: &[u8]) -> bool {
    if name.starts_with(b"nvme") || name.starts_with(b"mmcblk") || name.starts_with(b"loop") {
        name.contains(&b'p')
            && !name.ends_with(b"loop")
            && name.iter().rposition(|&v| v == b'p').is_some_and(|i| i > 3)
    } else {
        [b"sd", b"vd", b"hd"].iter().any(|s| name.starts_with(*s))
            && name.last().is_some_and(u8::is_ascii_digit)
    }
}
fn selected(o: &Args, name: &[u8]) -> bool {
    if let Some(v) = o.value(b'p') {
        return v.split(|&c| c == b',').any(|part| {
            part == b"ALL"
                || name == part
                || name.strip_prefix(part).is_some_and(|v| {
                    v.strip_prefix(b"p")
                        .unwrap_or(v)
                        .iter()
                        .all(u8::is_ascii_digit)
                })
        });
    }
    if !o.operands.is_empty() {
        return o.operands.iter().any(|v| {
            v == "ALL" || v.as_bytes().strip_prefix(b"/dev/").unwrap_or(v.as_bytes()) == name
        });
    }
    o.has(b'p') || !partition(name)
}
fn body(w: &mut impl Write, o: &Args, name: &[u8], d: &Disk, dt: f64, scale: f64) -> Result<()> {
    let [tps, r, s, discard] = rates(d, dt, scale);
    if o.has(b'z') && tps == 0. && d[15] == 0 {
        return Ok(());
    }
    let pretty = o.has(b'Y') || o.has(b'h');
    if !pretty {
        w.write_all(name)?;
        write!(
            w,
            "{:width$}",
            "",
            width = 13usize.saturating_sub(name.len())
        )?
    }
    let dec = o.dec;
    let human = o.has(b'X') || o.has(b'h');
    let field = |w: &mut dyn Write, mut n: f64| -> Result<()> {
        if human {
            let mut unit = if scale == 2048. {
                1
            } else if scale == 2097152. {
                2
            } else {
                0
            };
            while n >= 1024. && unit < 4 {
                n /= 1024.;
                unit += 1
            }
            write!(w, " {n:10.dec$}{}", b"kMGTP"[unit] as char)
        } else {
            write!(w, " {n:11.dec$}")
        }
    };
    if o.has(b's') {
        let kb = r + s + discard;
        let avg = ratio(d[3] as f64 + d[7] as f64 + d[14] as f64, tps * dt);
        write!(
            w,
            " {tps:8.dec$} {kb:11.dec$} {avg:8.dec$} {:8.dec$} {:7.dec$}",
            d[10] as f64 / dt / 1000.,
            d[9] as f64 / dt / 10.
        )?
    } else if o.has(b'x') {
        for i in [0, 4, 11] {
            let ios = d[i] as f64;
            let merged = d[i + 1] as f64;
            write!(w, " {:7.dec$}", ios / dt)?;
            field(w, d[i + 2] as f64 / scale / dt)?;
            write!(
                w,
                " {:8.dec$} {:6.dec$} {:7.dec$} {:8.dec$}",
                merged / dt,
                ratio(merged * 100., ios + merged),
                await_ms(d, i),
                ratio(d[i + 2] as f64 / 2., ios)
            )?
        }
        write!(
            w,
            " {:7.dec$} {:7.dec$} {:7.dec$} {:6.dec$}",
            d[15] as f64 / dt,
            ratio(d[16] as f64, d[15] as f64),
            d[10] as f64 / dt / 1000.,
            d[9] as f64 / dt / 10.
        )?;
    } else {
        write!(w, " {tps:8.dec$}")?;
        for v in [r, s, discard] {
            field(w, v)?
        }
        for i in [2, 6, 13] {
            if human {
                field(w, d[i] as f64 / scale)?
            } else {
                write!(w, " {:10}", d[i] / scale as u64)?
            }
        }
    }
    if pretty {
        write!(w, " ")?;
        w.write_all(name)?
    }
    writeln!(w)
}
pub(super) fn run(o: &Args, w: &mut impl Write) -> Result<()> {
    let p = root();
    let show_cpu = o.has(b'c') || !o.has(b'd');
    let show_disk = !o.has(b'c') || o.has(b'd') || o.has(b'x') || o.has(b'p');
    if o.value(b'+').is_some() && o.has(b'f')
        || o.has(b'H') && !o.has(b'g')
        || [b'k', b'm', b'G'].iter().filter(|&&f| o.has(f)).count() > 1
    {
        return Err(bad());
    }
    let (unit, scale) = if o.has(b'm') {
        ("MB", 2048.)
    } else if o.has(b'G') {
        ("GB", 2097152.)
    } else if !o.has(b'k') && env::var_os("POSIXLY_CORRECT").is_some() {
        ("Blk", 1.)
    } else {
        ("kB", 2.)
    };
    let mut old = BTreeMap::new();
    let mut prev = [0; 10];
    let mut last = Instant::now();
    let skip = o.has(b'y') && o.interval() > 0;
    for i in 0..u64::from(o.count()) + u64::from(skip) {
        if i > 0 {
            wait(o.interval())?
        }
        let time = seconds()?;
        let stats = p.system_stat()?;
        let ticks = array(
            &stats
                .iter()
                .find(|(k, _)| k == b"cpu")
                .ok_or_else(invalid)?
                .1,
        );
        let now = if show_disk {
            read(o, &p)?
        } else {
            Disks::new()
        };
        let dt = if i == 0 {
            uptime(&p)?
        } else {
            last.elapsed().as_secs_f64().max(1e-9)
        };
        last = Instant::now();
        if i == 0 {
            header(
                w,
                time,
                stats
                    .iter()
                    .filter(|(k, _)| k.starts_with(b"cpu"))
                    .count()
                    .saturating_sub(1),
                &live_system()?,
            )?
        }
        if i > 0 || !skip {
            writeln!(w)?;
            if o.has(b'U') {
                writeln!(w, "{time}")?
            } else if o.has(b't') {
                writeln!(w, "{}", stamp(time, "%m/%d/%y %T")?)?
            }
            if show_cpu {
                writeln!(w, "avg-cpu:  %user   %nice %system %iowait  %steal   %idle")?;
                write!(w, "       ")?;
                for n in compact(cpu(ticks, prev)) {
                    write!(w, " {n:7.prec$}", prec = o.dec)?
                }
                writeln!(w, "\n")?;
            }
            if show_disk {
                let pretty = o.has(b'h') || o.has(b'Y');
                if !pretty {
                    write!(w, "Device       ")?
                }
                if o.has(b's') {
                    write!(w, "      tps        {unit}/s    await   aqu-sz   %util")?
                } else if o.has(b'x') {
                    for c in ['r', 'w', 'd'] {
                        write!(
                            w,
                            "     {c}/s       {c}{unit}/s   {c}rqm/s  %{c}rqm {c}_await {c}areq-sz"
                        )?
                    }
                    write!(w, "     f/s f_await  aqu-sz  %util")?
                } else {
                    write!(w,"      tps    {unit}_read/s    {unit}_wrtn/s    {unit}_dscd/s    {unit}_read    {unit}_wrtn    {unit}_dscd")?
                }
                if pretty {
                    write!(w, " Device")?
                }
                writeln!(w)?;
                let mut sum = [0u64; 17];
                for (name, value) in &now {
                    if !selected(o, name)
                        || (o.operands.is_empty() && !o.has(b'p') && value.iter().all(|&n| n == 0))
                    {
                        continue;
                    }
                    let d = delta(*value, old.get(name).copied().unwrap_or_default());
                    for (v, n) in sum.iter_mut().zip(d) {
                        *v = v.saturating_add(n)
                    }
                    if !o.has(b'H') {
                        body(w, o, name, &d, dt, scale)?
                    }
                }
                if let Some(group) = o.value(b'g') {
                    body(w, o, group, &sum, dt, scale)?
                }
            }
            w.flush()?;
        }
        prev = ticks;
        old = now;
    }
    Ok(())
}
