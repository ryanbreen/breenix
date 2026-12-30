//! Take the restartable wait's signal check out of syscall/mod.rs, and the choice
//! of the thread for a signal out of process/manager.rs, neither of which compiles
//! on the host as a whole.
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

fn items(file: &str, markers: &[&str]) -> String {
    let path = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("../../kernel/src").join(file);
    println!("cargo:rerun-if-changed={}", path.display());
    let source = fs::read_to_string(path).unwrap();
    markers.iter().map(|marker| item(&source, marker)).collect::<Vec<_>>().join("\n")
}

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let checks = ["fn signal_wait_thread()", "fn signal_wait_signals()", "pub fn check_signals_for_restartable_wait()"];
    fs::write(out.join("syscall.rs"), items("syscall/mod.rs", &checks)).unwrap();
    let takers = [
        "pub fn route_pending_signals_to(",
        "fn move_process_signal(",
        "pub(crate) fn gather_process_signal(",
        "pub fn take_signal(",
        "pub fn signal_recipient(",
        "pub fn signal_told(",
        "pub fn queue_process_signal(",
        "fn signal_wake(",
        "fn wake_of(",
    ];
    let manager = items("process/manager.rs", &takers);
    fs::write(out.join("manager.rs"), format!("impl ProcessManager {{\n{manager}\n}}\n")).unwrap();
}
