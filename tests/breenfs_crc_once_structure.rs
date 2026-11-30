//! Gap plan F5 (M5): on the BreenFS write path, each data block's CRC-32C is
//! computed once.
//!
//! `Files::replace_extent` copies each block into the buffer that publication
//! writes and computes its CRC in the same pass. Publication (`prepare`) then
//! checks data blocks against their REF CRCs only for the bare `commit` API,
//! whose caller supplies both the blocks and the CRCs; the Files paths, whose
//! CRCs came from that pass, do not compute them a second time.
use std::{fs, path::PathBuf};

fn source(relative: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(relative);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

/// The text from `signature` through the brace that closes its body.
fn body<'a>(text: &'a str, signature: &str) -> &'a str {
    let start = text.find(signature).unwrap_or_else(|| panic!("`{signature}` not found"));
    block_from(&text[start..])
}

/// From the start of `text` through the brace closing the first block opened in it.
fn block_from(text: &str) -> &str {
    let open = text.find('{').expect("a block");
    let mut depth = 0usize;
    for (i, c) in text[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &text[..open + i + 1];
                }
            }
            _ => {}
        }
    }
    panic!("unbalanced braces after `{}`", &text[..open.min(text.len())]);
}

/// Where `text` names a CRC-32C routine, from either BreenFS module.
fn crc_calls(text: &str) -> Vec<usize> {
    let mut at: Vec<usize> = ["crc32c::", "crc32c_copy::"]
        .iter()
        .flat_map(|module| text.match_indices(module).map(|(i, _)| i))
        .collect();
    at.sort_unstable();
    at
}

#[test]
fn replace_extent_computes_each_crc_once_while_staging_the_published_copy() {
    let ops = source("kernel/src/fs/breenfs/ops.rs");
    let replace = body(&ops, "fn replace_extent(");
    let calls = crc_calls(replace);
    assert_eq!(
        calls.len(),
        1,
        "replace_extent should name CRC-32C once, for the copy into the published buffer:\n{replace}"
    );
    assert!(
        replace.contains("crc32c_copy::checksum_copy("),
        "replace_extent's one CRC computation should be the copying one:\n{replace}"
    );
}

#[test]
fn publication_checks_data_crcs_only_for_caller_supplied_blocks() {
    let commit = source("kernel/src/fs/breenfs/commit.rs");
    let prepare = body(&commit, "fn prepare<");
    let guard = "if check == DataCheck::Verify {";
    let verify = prepare
        .find(guard)
        .map(|at| block_from(&prepare[at..]))
        .unwrap_or_else(|| panic!("prepare has no `{guard}` block:\n{prepare}"));
    let verify_start = prepare.find(guard).unwrap();
    let verify_end = verify_start + verify.len();
    let outside: Vec<_> = crc_calls(prepare)
        .into_iter()
        .filter(|at| !(verify_start..verify_end).contains(at))
        .collect();
    assert!(
        outside.is_empty(),
        "prepare computes data CRCs outside its Verify block: {outside:?}\n{prepare}"
    );
    assert!(verify.contains("crc32c::"), "the Verify block should check the CRCs:\n{verify}");

    for (caller, check) in [
        ("pub fn commit<", "DataCheck::Verify"),
        ("pub(crate) fn commit_files_trimming<", "DataCheck::Computed"),
        ("pub fn prepare_settled_files<", "DataCheck::Computed"),
    ] {
        let text = body(&commit, caller);
        assert!(
            text.contains("prepare(") && text.contains(check),
            "`{caller}` should prepare with {check}:\n{text}"
        );
    }
}
