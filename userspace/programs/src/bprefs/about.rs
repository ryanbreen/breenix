//! The About pane: what the running system says about itself, read live each
//! time the pane loads. The kernel line and the memory total are required; a
//! row whose source cannot be read shows that error instead of a value.

pub struct About {
    /// `/proc/version`, without its line end.
    pub kernel: String,
    /// The userland generation `/etc/.breenix-factory` records.
    pub userland: Result<String, String>,
    pub machine: &'static str,
    /// Processors `/proc/cpuinfo` lists.
    pub processors: Result<usize, String>,
    /// `MemTotal` from `/proc/meminfo`, in kB.
    pub memory_kb: u64,
    /// The display mode: width, height, and scale.
    pub display: Result<(u32, u32, u32), String>,
    pub pci: Result<Vec<String>, String>,
    pub usb: Result<Vec<String>, String>,
}

/// The `MemTotal:` value of /proc/meminfo, in kB.
pub fn memory_total_kb(meminfo: &str) -> Option<u64> {
    let line = meminfo.lines().find_map(|line| line.strip_prefix("MemTotal:"))?;
    let mut words = line.split_whitespace();
    let value = words.next()?.parse().ok()?;
    (words.next() == Some("kB") && words.next().is_none()).then_some(value)
}

/// How many `processor` entries /proc/cpuinfo has.
pub fn processor_count(cpuinfo: &str) -> usize {
    cpuinfo
        .lines()
        .filter(|line| line.split(':').next().is_some_and(|key| key.trim() == "processor"))
        .count()
}

/// What the kernel's /proc/version line says about its release.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Release {
    pub version: Option<String>,
    pub build: Option<String>,
    pub toolchain: Option<String>,
}

/// The word after "version" without the system's name, the commit after "commit=" cut to 12 characters, and the
/// parenthesised group that starts with "rustc". A line without them yields an empty `Release`.
pub fn kernel_release(line: &str) -> Release {
    let version = line.split_whitespace().skip_while(|w| *w != "version").nth(1).map(|v| v.trim_end_matches("-breenix").to_string());
    let build = line
        .split_whitespace()
        .find_map(|w| w.strip_prefix("commit="))
        .filter(|c| !c.is_empty())
        .map(|c| c.chars().take(12).collect());
    let toolchain = line.split('(').skip(1).filter_map(|s| s.split(')').next()).find(|s| s.starts_with("rustc")).map(str::to_string);
    Release { version, build, toolchain }
}

fn memory(kb: u64) -> String {
    if kb >= 1024 * 1024 {
        format!("{:.1} GB", kb as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} MB", kb / 1024)
    }
}

/// The About pane's hardware rows. A device list appears only when it found devices: a
/// missing or failing lister is not something to show (#4385).
pub fn hardware_rows(about: &About) -> Vec<(&'static str, String)> {
    let devices = |r: &Result<Vec<String>, String>| match r {
        Ok(lines) if !lines.is_empty() => Some(lines.len().to_string()),
        _ => None,
    };
    let mut rows = vec![
        ("Machine", about.machine.to_string()),
        ("Processors", about.processors.as_ref().map(|n| n.to_string()).unwrap_or_else(|_| String::from("Unavailable"))),
        ("Memory", memory(about.memory_kb)),
        ("Display", about.display.as_ref().map(|(w, h, s)| format!("{w} \u{00d7} {h} at {s}\u{00d7}")).unwrap_or_else(|_| String::from("Unavailable"))),
    ];
    for (label, list) in [("PCI devices", &about.pci), ("USB devices", &about.usb)] {
        if let Some(found) = devices(list) {
            rows.push((label, found));
        }
    }
    rows
}

/// The About pane's software rows: the userland generation when the system records one, and the
/// kernel's toolchain when /proc/version names one.
pub fn software_rows(about: &About) -> Vec<(&'static str, String)> {
    let mut rows: Vec<_> = about.userland.iter().map(|generation| ("Userland", generation.clone())).collect();
    if let Some(toolchain) = kernel_release(&about.kernel).toolchain {
        rows.push(("Toolchain", toolchain));
    }
    rows
}

/// The first line of a file, without its line end.
pub fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or("").to_string()
}

/// A command's standard output as lines, for the device lists.
fn lines_of(program: &str) -> Result<Vec<String>, String> {
    let out = std::process::Command::new(program)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if !out.status.success() {
        return Err(format!("{program}: {}", out.status));
    }
    Ok(String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).collect())
}

fn read_text(path: &str) -> Result<String, String> {
    std::fs::read(path).map(|b| String::from_utf8_lossy(&b).into_owned()).map_err(|e| format!("{path}: {e}"))
}

/// Read the pane's rows. `display` is the GPU core's current mode, read by the caller.
pub fn read(display: Result<(u32, u32, u32), String>) -> Result<About, String> {
    let kernel = first_line(&read_text("/proc/version")?);
    let memory_kb = memory_total_kb(&read_text("/proc/meminfo")?).ok_or("/proc/meminfo: no MemTotal")?;
    Ok(About {
        kernel,
        userland: read_text("/etc/.breenix-factory").map(|t| first_line(&t)),
        machine: std::env::consts::ARCH,
        processors: read_text("/proc/cpuinfo").map(|t| processor_count(&t)),
        memory_kb,
        display,
        pci: lines_of("/usr/bin/lspci"),
        usb: lines_of("/usr/bin/lsusb"),
    })
}
