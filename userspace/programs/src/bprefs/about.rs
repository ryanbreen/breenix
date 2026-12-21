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
