//! What the user turned on or off, for the next run: a file under the home folder with a line `key=value` for each.
use std::path::Path;

pub const FILE: &str = ".config/breenix/guskit";

pub fn get(file: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(file).ok()?;
    text.lines().filter_map(|line| line.split_once('=')).find(|(k, _)| *k == key).map(|(_, value)| value.into())
}
/// Write one, and leave the others as they are.
pub fn put(file: &Path, key: &str, value: &str) -> std::io::Result<()> {
    let old = std::fs::read_to_string(file).unwrap_or_default();
    let others = old.lines().filter(|line| line.split_once('=').is_none_or(|(k, _)| k != key));
    let text: String = others.map(str::to_owned).chain([format!("{key}={value}")]).map(|line| line + "\n").collect();
    file.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(file, text))
}
