//! Take the restartable wait's signal check out of syscall/mod.rs, which does
//! not compile on the host as a whole.
use std::{env, fs, path::PathBuf};

fn item(source: &str, marker: &str) -> String {
    let start = source.find(marker).unwrap_or_else(|| panic!("missing {marker}"));
    let brace = start + source[start..].find('{').unwrap();
    let mut depth = 0;
    for (offset, byte) in source.bytes().enumerate().skip(brace) {
        match byte {
            b'{' => depth += 1,
            b'}' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return source[start..=offset].to_owned();
        }
    }
    panic!("unclosed {marker}");
}

fn main() {
    let path = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("../../kernel/src/syscall/mod.rs");
    println!("cargo:rerun-if-changed={}", path.display());
    let source = fs::read_to_string(path).unwrap();
    let items = ["fn signal_wait_thread()", "fn signal_wait_signals()", "pub fn check_signals_for_restartable_wait()"]
        .map(|marker| item(&source, marker));
    fs::write(PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("syscall.rs"), items.join("\n")).unwrap();
}
