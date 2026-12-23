use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

fn source_files(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            source_files(&path, files);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
}

fn markers(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            if let Some(marker) = map.get("marker").and_then(Value::as_str) {
                if marker.starts_with("[bwm]") {
                    found.push(marker.to_owned());
                }
            }
            for value in map.values() {
                markers(value, found);
            }
        }
        Value::Array(items) => {
            for value in items {
                markers(value, found);
            }
        }
        _ => {}
    }
}

#[test]
fn boot_markers_are_preserved_in_bwm_sources() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let catalog: Value = serde_json::from_slice(&fs::read(root.join("docs/boot-path.json")).unwrap()).unwrap();
    let mut expected = Vec::new();
    markers(&catalog, &mut expected);
    assert!(!expected.is_empty(), "no bwm markers found in boot catalog");
    let mut files = vec![root.join("userspace/programs/src/bwm.rs")];
    source_files(&root.join("userspace/programs/src/bwm"), &mut files);
    let sources: Vec<String> = files.iter().map(|file| fs::read_to_string(file).unwrap()).collect();
    for marker in expected {
        assert!(sources.iter().any(|source| source.contains(&marker)), "missing bwm marker: {marker}");
    }
}

#[test]
fn bwm_has_no_architecture_branches() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = vec![root.join("userspace/programs/src/bwm.rs")];
    source_files(&root.join("userspace/programs/src/bwm"), &mut files);
    for file in files {
        assert!(!fs::read_to_string(&file).unwrap().contains("target_arch"), "architecture branch in {}", file.display());
    }
}

#[test]
fn bwm_reads_the_grabbed_core_descriptor_instead_of_terminal_bytes() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let main = fs::read_to_string(root.join("userspace/programs/src/bwm.rs")).unwrap();
    let input = fs::read_to_string(root.join("userspace/programs/src/bwm/input.rs")).unwrap();
    let reader = fs::read_to_string(root.join("libs/libbreenix/src/input.rs")).unwrap();
    assert!(reader.contains("\"/dev/input/events\""));
    assert!(input.contains("Reader::open(true)"));
    assert!(input.contains(".grab(&[])"));
    assert!(input.contains(".read("));
    assert!(main.contains("stream.fd()"));
    let mut files = vec![root.join("userspace/programs/src/bwm.rs")];
    source_files(&root.join("userspace/programs/src/bwm"), &mut files);
    for file in files {
        let mut source = fs::read_to_string(&file).unwrap();
        if file.ends_with("bwm/question.rs") {
            // The toolkit's dialog takes its pointer as an `InputState`, made there from the
            // events of bwm's own window and not from the device: its import and that one call.
            for (allowed, rest) in [("use libbui::{InputState, ", "use libbui::{"), ("InputState::from_raw(", "from_raw(")] {
                assert_eq!(source.matches(allowed).count(), 1, "{allowed} in {}", file.display());
                source = source.replace(allowed, rest);
            }
        }
        for legacy in ["InputParser", "InputState", "stdin", "tcgetattr", "cfmakeraw",
                       "tcsetattr", "mouse_pos()", "mouse_state_with_scroll()", "key_state()",
                       "GET_MOUSE_POS", "target_arch"] {
            assert!(!source.contains(legacy), "{legacy} in {}", file.display());
        }
        let compact: String = source.chars().filter(|c| !c.is_whitespace()).collect();
        for arity in 0..=6 {
            assert!(!compact.contains(&format!("syscall{arity}(413")), "syscall 413 in {}", file.display());
        }
    }
}

#[test]
fn pointer_ranges_come_from_the_shared_input_descriptor() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let input = fs::read_to_string(root.join("userspace/programs/src/bwm/input.rs")).unwrap();
    let reader = fs::read_to_string(root.join("libs/libbreenix/src/input.rs")).unwrap();
    let producer = fs::read_to_string(root.join("kernel/src/input/stream_ioctl.rs")).unwrap();
    assert!(input.contains(".capabilities("));
    assert!(reader.contains("abi::ioctl::CAPABILITIES"));
    assert!(producer.contains("ioctl::CAPABILITIES"));
}

#[test]
fn restricted_grabs_follow_compositor_claims() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let bwm = fs::read_to_string(root.join("userspace/programs/src/bwm.rs")).unwrap();
    let claim = bwm.find("scope.spawn(session::claim)").unwrap();
    let await_claim = bwm.find("match claim.join()").unwrap();
    let grab = bwm.find("input::Stream::new()").unwrap();
    assert!(claim < await_claim && await_claim < grab);
    let claim_result = &bwm[await_claim..bwm[await_claim..].find("clock.participate()").unwrap() + await_claim];
    assert!(claim_result.contains("Ok(epoch)"));
    assert!(claim_result.contains("Err(e)"));
    assert!(claim_result.contains("process::exit(1)"));
    let input = fs::read_to_string(root.join("userspace/programs/src/bwm/input.rs")).unwrap();
    assert!(input.contains("input_device_selection"));
    assert!(input.contains("BREENIX_INPUT_DEVICES"));
    let kiosk = fs::read_to_string(root.join("userspace/programs/src/kiosk_test.rs")).unwrap();
    assert!(kiosk.find("window::claim_compositor()").unwrap() < kiosk.find("input_device_selection").unwrap());
    assert!(kiosk.contains("BREENIX_INPUT_DEVICES"));
    assert!(kiosk.contains("reader.grab("));
}
