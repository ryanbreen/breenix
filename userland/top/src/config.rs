//! top(1) §6 paths, precedence and inspect records. The settings encoding
//! is private to Breenix. No rc input is interpreted as a sequence of keys.
use super::{delay, number, parse_with, window, Options, Predicate, Window};
use std::{
    env, fs,
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

fn personal() -> Option<PathBuf> {
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    if let Some(old) = home
        .as_ref()
        .map(|p| p.join(".toprc"))
        .filter(|p| p.is_file())
    {
        return Some(old);
    }
    let dir = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| Some(home?.join(".config")))?;
    Some(dir.join("procps/toprc"))
}

impl Options {
    pub(super) fn defaults() -> Self {
        Self {
            windows: std::array::from_fn(Window::new),
            summary_scale: 1,
            delay: Duration::from_secs(3),
            ..Self::default()
        }
    }

    pub fn startup(args: &[&[u8]], privileged: bool) -> Result<Self, Vec<u8>> {
        Self::load(args, personal(), Path::new("/etc"), privileged)
    }
    pub(super) fn load(
        args: &[&[u8]],
        path: Option<PathBuf>,
        etc: &Path,
        privileged: bool,
    ) -> Result<Self, Vec<u8>> {
        let mut o = Self::defaults();
        if !matches!(args, [b"-A" | b"--apply-defaults"]) {
            let default = etc.join("topdefaultrc");
            for source in path.iter().chain([&default]) {
                if let Ok(bytes) = fs::read(source) {
                    o = Self::decode(&bytes).ok_or_else(|| {
                        [
                            b"invalid top configuration: ",
                            source.as_os_str().as_encoded_bytes(),
                        ]
                        .concat()
                    })?;
                    break;
                }
            }
        }
        o.path = path;
        if !privileged {
            if let Ok(raw) = fs::read(etc.join("toprc")) {
                // top(1) §6d permits trailing comments on both lines.
                let mut lines = raw
                    .split(|&b| b == b'\n')
                    .map(|line| line.split(|&b| b == b'#').next().unwrap().trim_ascii());
                if lines.next() == Some(b"s") {
                    o.secure = true;
                    if let Some(d) = lines.next().and_then(|v| delay(v).ok()) {
                        o.delay = d;
                    }
                }
            }
        }
        parse_with(args, o)
    }
    pub fn save(&self) -> io::Result<()> {
        let path = self.path.as_deref().ok_or(io::ErrorKind::NotFound)?;
        let dir = path.parent().ok_or(io::ErrorKind::NotFound)?;
        fs::create_dir_all(dir)?;
        let temp = dir.join(format!(".toprc.{}", std::process::id()));
        // open(2): private user settings, replace only after a complete write.
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        if let Err(e) = file
            .write_all(&self.encode())
            .and_then(|_| file.flush())
            .and_then(|_| fs::rename(&temp, path))
        {
            let _ = fs::remove_file(temp);
            return Err(e);
        }
        Ok(())
    }
    fn encode(&self) -> Vec<u8> {
        let mut out = format!(
            "Breenix top 1\n{} {} {} {} {} {} {} {}\n",
            self.current,
            self.alternate,
            self.solaris,
            self.delay.as_nanos(),
            self.summary_scale,
            self.task_scale,
            self.task_time,
            self.extra_width
        )
        .into_bytes();
        for w in &self.windows {
            out.extend(&w.name);
            out.push(b'\n');
            for name in &w.fields {
                if w.hidden.contains(name) {
                    out.push(b'-');
                }
                out.extend(name.as_bytes());
                out.push(b' ');
            }
            out.push(b'\n');
            let flags = [
                w.off,
                w.active,
                w.cumulative,
                w.numeric_left,
                w.text_right,
                w.suppress_zero,
                w.mark_sort,
                w.forest,
                w.color,
                w.no_bold,
                w.highlight,
                w.reverse,
                w.coordinates,
                w.hide_load,
                w.ascending,
                w.cores,
                w.args,
            ];
            out.extend(flags.map(|v| b'0' + u8::from(v)));
            out.extend(
                format!(
                    " {} {} {} {} {} {} {} {} ",
                    w.order,
                    w.limit,
                    w.cpu_mode,
                    w.mem_mode,
                    w.adjacent,
                    w.combine,
                    w.physical,
                    w.hybrid
                )
                .bytes(),
            );
            out.extend(w.colors.map(|v| v + b'0'));
            out.push(b'\n');
        }
        for (i, w) in self.windows.iter().enumerate() {
            for pred in &w.predicates {
                out.extend(format!("filter {i} {} ", pred.exact).bytes());
                out.extend(pred.raw());
                out.push(b'\n');
            }
        }
        for entry in &self.entries {
            out.extend(entry);
            out.push(b'\n');
        }
        out
    }
    fn decode(raw: &[u8]) -> Option<Self> {
        let mut o = Self::defaults();
        let mut lines = raw.split(|&b| b == b'\n').peekable();
        if lines.peek() == Some(&b"Breenix top 1".as_slice()) {
            lines.next();
            let mut parts = lines.next()?.split(|&b| b == b' ');
            o.current = number(parts.next()?)?;
            o.alternate = number(parts.next()?)?;
            o.solaris = number(parts.next()?)?;
            o.delay = Duration::from_nanos(number(parts.next()?)?);
            o.summary_scale = number(parts.next()?)?;
            o.task_scale = number(parts.next()?)?;
            o.task_time = number(parts.next()?)?;
            o.extra_width = number(parts.next()?)?;
            if o.current >= 4
                || o.summary_scale >= 6
                || o.task_scale >= 5
                || o.task_time >= 5
                || !(-1..=512).contains(&o.extra_width)
                || o.delay.as_nanos() > i64::MAX as u128
            {
                return None;
            }
            for w in &mut o.windows {
                w.name = super::clip(lines.next()?, 12);
                w.fields.clear();
                w.hidden.clear();
                for col in lines
                    .next()?
                    .split(|&b| b == b' ')
                    .filter(|s| !s.is_empty())
                {
                    let name = window::field(col.strip_prefix(b"-").unwrap_or(col))?;
                    if w.fields.contains(&name) {
                        return None;
                    }
                    w.fields.push(name);
                    if col.starts_with(b"-") {
                        w.hidden.insert(name);
                    }
                }
                if w.fields.len() != window::fields().count() {
                    return None;
                }
                let mut parts = lines.next()?.split(|&b| b == b' ');
                let flags: [u8; 17] = parts.next()?.try_into().ok()?;
                if !flags.iter().all(|b| matches!(b, b'0' | b'1')) {
                    return None;
                }
                [
                    w.off,
                    w.active,
                    w.cumulative,
                    w.numeric_left,
                    w.text_right,
                    w.suppress_zero,
                    w.mark_sort,
                    w.forest,
                    w.color,
                    w.no_bold,
                    w.highlight,
                    w.reverse,
                    w.coordinates,
                    w.hide_load,
                    w.ascending,
                    w.cores,
                    w.args,
                ] = flags.map(|v| v == b'1');
                w.order = window::field(parts.next()?)?;
                if window::unavailable(w.order) {
                    return None;
                }
                w.limit = number(parts.next()?)?;
                w.cpu_mode = number(parts.next()?)?;
                w.mem_mode = number(parts.next()?)?;
                w.adjacent = number(parts.next()?)?;
                w.combine = number(parts.next()?)?;
                w.physical = number(parts.next()?)?;
                w.hybrid = number(parts.next()?)?;
                let colors: [u8; 5] = parts.next()?.try_into().ok()?;
                if w.hybrid >= 4
                    || w.cpu_mode >= 4
                    || w.mem_mode >= 5
                    || !(1..=8).contains(&w.adjacent)
                    || !w.combine.is_power_of_two()
                    || !colors.iter().all(|v| (b'0'..=b'8').contains(v))
                {
                    return None;
                }
                w.colors = colors.map(|v| v - b'0');
            }
        }
        for line in lines {
            if line.is_empty() || line.starts_with(b"#") {
                continue;
            }
            if let Some(rest) = line.strip_prefix(b"filter ") {
                let mut parts = rest.splitn(3, |&b| b == b' ');
                let i = number::<usize>(parts.next()?)?;
                let exact = number(parts.next()?)?;
                o.windows
                    .get_mut(i)?
                    .predicates
                    .push(Predicate::parse(parts.next()?, exact)?);
            } else {
                // Inspect entries are hand edited. Skip incomplete entries
                // independently and keep tabs within the command or path.
                let mut parts = line.splitn(3, |&b| b == b'\t');
                if matches!(parts.next(), Some(b"file" | b"pipe"))
                    && parts.next().is_some_and(|s| !s.is_empty())
                    && parts.next().is_some_and(|s| !s.is_empty())
                {
                    o.entries.push(line.to_vec());
                }
            }
        }
        Some(o)
    }
}

impl Predicate {
    pub(super) fn raw(&self) -> Vec<u8> {
        let mut out = Vec::new();
        if self.invert {
            out.push(b'!');
        }
        out.extend(self.name.as_bytes());
        out.push(self.test);
        out.extend(&self.value);
        out
    }
}
