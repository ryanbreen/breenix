//! `target_os = "breenix"` means the kernel in the kernel's sources, which have two sides: one for
//! the kernel, and one for the tools. A program of Breenix, such as mkfs.breenfs, needs that of the
//! tools on the kernel's own target. So for that target `src/sources.rs` leads to copies in which
//! the kernel has a name of its own.
use std::path::{Path, PathBuf};
use std::{env, fs};

const PATH: &str = "#[path = \"";

/// Copy a source and those that it leads to, and give its new place.
fn copy(from: &Path, out: &Path) -> PathBuf {
    println!("cargo:rerun-if-changed={}", from.display());
    let text = fs::read_to_string(from).unwrap_or_else(|e| panic!("{}: {e}", from.display()));
    let folder = from.parent().unwrap();
    for name in text.split(PATH).skip(1).filter_map(|rest| rest.split('"').next()) {
        copy(&folder.join(name), out);
    }
    let to = out.join(from.file_name().unwrap());
    fs::write(&to, text.replace("target_os = \"breenix\"", "feature = \"kernel\"")).unwrap();
    to
}

fn main() {
    println!("cargo:rerun-if-changed=src/sources.rs");
    if env::var("CARGO_CFG_TARGET_OS").unwrap() != "breenix" {
        return;
    }
    let src = Path::new(&env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("src");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let text = fs::read_to_string(src.join("sources.rs")).unwrap();
    let mut parts = text.split(PATH);
    let mut sources = parts.next().unwrap().to_owned();
    for part in parts {
        let (name, rest) = part.split_once('"').unwrap();
        let from = src.join(name);
        let to = if name.contains("/kernel/") { copy(&from, &out) } else { from };
        sources += &format!("{PATH}{}\"{rest}", to.display());
    }
    fs::write(out.join("sources.rs"), sources).unwrap();
}
