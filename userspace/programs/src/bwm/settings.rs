//! Startup configuration. Paths use the same root rule as BreenGL's fonts.
use std::{fs, path::{Path, PathBuf}};

pub struct Paths { pub hotkeys: PathBuf, pub bwm: PathBuf }
impl Paths {
    pub fn from_root(root: Option<&Path>) -> Self {
        let root = root.unwrap_or(Path::new("/"));
        Self { hotkeys: root.join("etc/hotkeys.conf"), bwm: root.join("etc/bwm.conf") }
    }
    pub fn environment() -> Self {
        let root = std::env::var_os("BREENIX_CONFIG_ROOT");
        Self::from_root(root.as_deref().map(Path::new))
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Settings { pub font_size: f32, pub clock_visible: bool, pub display_mode: Option<(u32, u32)>, pub display_scale: Option<u32>, pub look: Option<String>, pub light: bool, pub warnings: Vec<String> }
impl Default for Settings {
    fn default() -> Self { Self { font_size: 14.0, clock_visible: true, display_mode: None, display_scale: None, look: None, light: false, warnings: Vec::new() } }
}
impl Settings {
    /// Read `key=value` lines and `#` comments. A line that cannot be used costs only itself: it
    /// is passed over with a warning that names it. Of a key given twice, the first line counts.
    pub fn parse(text: &str) -> Self {
        let mut value = Self::default();
        let mut set = Vec::new();
        for (i, line) in text.lines().enumerate() {
            if line.trim().is_empty() || line.starts_with('#') { continue; }
            let taken = match line.split_once('=') {
                Some((key, _)) if set.contains(&key) => Err("the setting is there twice"),
                Some((key, data)) => value.set(key, data).map(|()| set.push(key)),
                None => Err("no = between a setting and its value"),
            };
            if let Err(why) = taken { value.warnings.push(format!("line {} is passed over, {why}: {line}", i + 1)); }
        }
        value
    }

    fn set(&mut self, key: &str, data: &str) -> Result<(), &'static str> {
        let on = match data { "true" => Some(true), "false" => Some(false), _ => None };
        match key {
            "font.size" => {
                self.font_size = data.parse().ok().filter(|n| (6.0..=72.0).contains(n)).ok_or("not a size from 6 to 72")?;
            }
            "clock.visible" => self.clock_visible = on.ok_or("not true or false")?,
            // breengel::local_time reads this one, again and again, for each of the desktop's times.
            "clock.24-hour" => { on.ok_or("not true or false")?; }
            "display.mode" => {
                let side = |text: &str| text.bytes().all(|b| b.is_ascii_digit()).then(|| text.parse().ok()).flatten().filter(|n: &u32| *n > 0);
                let mode = data.split_once('x').and_then(|(w, h)| Some((side(w)?, side(h)?)));
                self.display_mode = Some(mode.ok_or("not a width and a height, such as 1920x1080")?);
            }
            "display.scale" => {
                self.display_scale = Some(match data { "1" => 1, "2" => 2, _ => return Err("not 1 or 2") });
            }
            // The name is `look`'s to know; bwm reports one that it does not.
            "look" => self.look = Some(data.into()),
            // breengel::look reads this one again and again, for the widgets of each program.
            "appearance" => self.light = match data { "light" => true, "dark" => false, _ => return Err("not dark or light") },
            _ => return Err("no such setting"),
        }
        Ok(())
    }

    /// The settings at `path`, or the defaults when there is no such file or it cannot be read.
    pub fn load(path: &Path) -> Self {
        match fs::read(path) {
            Ok(bytes) => Self::parse(&String::from_utf8_lossy(&bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => Self { warnings: vec![format!("not read: {e}")], ..Self::default() },
        }
    }
}

/// Replace display settings while preserving unrelated configuration bytes.
pub fn with_display(text: &str, mode: (u32, u32), scale: u32) -> String {
    let mut result = String::new();
    let (mut found_mode, mut found_scale) = (false, false);
    for line in text.split_inclusive('\n') {
        if line.starts_with("display.mode=") {
            result.push_str(&format!("display.mode={}x{}\n", mode.0, mode.1));
            found_mode = true;
        } else if line.starts_with("display.scale=") {
            result.push_str(&format!("display.scale={scale}\n"));
            found_scale = true;
        } else {
            result.push_str(line);
        }
    }
    if !found_mode || !found_scale {
        if !result.is_empty() && !result.ends_with('\n') { result.push('\n'); }
        if !found_mode { result.push_str(&format!("display.mode={}x{}\n", mode.0, mode.1)); }
        if !found_scale { result.push_str(&format!("display.scale={scale}\n")); }
    }
    result
}
