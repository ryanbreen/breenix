//! Run with `rustc --edition=2021 --test tests/self_host_tools.rs`.
#[path = "../userspace/programs/src/suite_support/self_host_behave.rs"]
mod self_host_behave;
#[path = "../libs/libbreenix/src/crypto/sha256.rs"]
mod sha256;

use self_host_behave::ToolTable;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn executes_only_the_digest_bound_rebuilt_path() {
    let root = std::env::temp_dir().join(format!("breenix-self-host-tools-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let fixture = Fixture(root);
    let profile = fixture.0.join(self_host_behave::PROFILE);
    fs::create_dir_all(&profile).unwrap();
    let mut digests = BTreeMap::new();
    for package in ["bcc", "bas", "bld", "bar", "bnm", "bmake"] {
        let script = format!("#!/bin/sh\nprintf '%s\\n' '{package}' \"$PATH\"\n");
        let executable = profile.join(package);
        fs::write(&executable, &script).unwrap();
        fs::set_permissions(executable, fs::Permissions::from_mode(0o755)).unwrap();
        let digest: String = sha256::sha256(script.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        digests.insert(package.to_owned(), digest);
    }
    let table = ToolTable::stage(&fixture.0, &digests).unwrap();
    let bin = fixture.0.join("rebuilt-bin");
    let rebuilt = bin.join("cc");
    let bundle = fixture.0.join("bundle/bin/cc");
    fs::create_dir_all(bundle.parent().unwrap()).unwrap();
    fs::copy(&rebuilt, &bundle).unwrap();

    let output = table.output("cc", &mut Command::new(&rebuilt)).unwrap();
    assert!(output.status.success());
    assert_eq!(
        output.stdout,
        format!("bcc\n{}:/bin\n", bin.display()).as_bytes()
    );

    for executable in [PathBuf::from("cc"), bundle] {
        let error = table
            .output("cc", Command::new(executable).env("PATH", &bin))
            .unwrap_err();
        assert!(error.contains("expected rebuilt executable"), "{error}");
    }

    // The compiler would invoke the linker, so a changed ld also stops cc.
    fs::write(bin.join("ld"), b"#!/bin/sh\nexit 0\n").unwrap();
    let error = table.output("cc", &mut Command::new(&rebuilt)).unwrap_err();
    assert!(
        error.contains("SHA-256 changed") && error.contains("/ld"),
        "{error}"
    );
    fs::copy(profile.join("bld"), bin.join("ld")).unwrap();

    fs::write(&rebuilt, b"#!/bin/sh\nexit 0\n").unwrap();
    let error = table.output("cc", &mut Command::new(&rebuilt)).unwrap_err();
    assert!(
        error.contains("SHA-256 changed") && error.contains("/cc"),
        "{error}"
    );
    assert!(table.verify_all().unwrap_err().contains("SHA-256 changed"));
}

/// An ELF64 relocatable file whose sections are `sections`, with their names in the last one.
fn relocatable(sections: &[(&str, &[u8])]) -> Vec<u8> {
    let machine: u16 = if cfg!(target_arch = "aarch64") { 183 } else { 62 };
    let mut object = vec![0u8; 64];
    object[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    let mut names = vec![0u8];
    let mut headers = vec![0u8; 64];
    let mut section = |object: &mut Vec<u8>, name: usize, kind: u32, contents: &[u8]| {
        let mut header = [0u8; 64];
        header[..4].copy_from_slice(&(name as u32).to_le_bytes());
        header[4..8].copy_from_slice(&kind.to_le_bytes());
        header[24..32].copy_from_slice(&(object.len() as u64).to_le_bytes());
        header[32..40].copy_from_slice(&(contents.len() as u64).to_le_bytes());
        headers.extend(header);
        object.extend(contents);
    };
    for (name, contents) in sections {
        section(&mut object, names.len(), 1, contents);
        names.extend(name.bytes().chain([0]));
    }
    let start = names.len();
    names.extend(b".shstrtab\0");
    section(&mut object, start, 3, &names);
    let headers_at = object.len() as u64;
    object.extend(headers);
    let count = sections.len() as u16 + 2;
    object[16..18].copy_from_slice(&1u16.to_le_bytes());
    object[18..20].copy_from_slice(&machine.to_le_bytes());
    object[40..48].copy_from_slice(&headers_at.to_le_bytes());
    object[58..60].copy_from_slice(&64u16.to_le_bytes());
    object[60..62].copy_from_slice(&count.to_le_bytes());
    object[62..64].copy_from_slice(&(count - 1).to_le_bytes());
    object
}

// toolchain/tests/bas/run.py holds the assembler's own output against its encodings.
#[test]
fn text_bytes_are_those_of_the_one_text_section() {
    let object = relocatable(&[(".text.cold", b"cold"), (".text", b"the code"), (".data", b"data")]);
    assert_eq!(self_host_behave::text_bytes(&object), Some(&b"the code"[..]));
    assert_eq!(self_host_behave::text_bytes(&relocatable(&[(".data", b"data")])), None);
    assert_eq!(self_host_behave::text_bytes(&relocatable(&[(".text", b"one"), (".text", b"two")])), None);
    assert_eq!(self_host_behave::text_bytes(&object[..object.len() - 1]), None);
}
