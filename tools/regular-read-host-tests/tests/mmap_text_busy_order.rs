//! A shared mmap with write authority of a running image is refused with
//! ETXTBSY (docs/plans/e3-page-cache.md 10.3). The refusal must come before
//! `map_file` clears the destination, so a refused MAP_FIXED request leaves
//! the mapping it would have replaced; and the request keeps its descriptor's
//! open description, whose write access counts in the file's writers, until
//! the binding is published, so a close meanwhile cannot let an exec start
//! sharing the file's pages.
//!
//! The binding gate makes the early check final: mmap holds it shared from
//! before the check through `bind`, and `deny_write` rises from 0 only while
//! an exec holds it as its writer (`fs/vfs/exec.rs`, `with_image`).
const MMAP: &str = include_str!("../../../kernel/src/syscall/mmap.rs");
const FD: &str = include_str!("../../../kernel/src/ipc/fd.rs");

/// The item that starts at `start`, through its closing brace at column 0.
fn item<'a>(source: &'a str, start: &str) -> &'a str {
    let from = source.find(start).unwrap_or_else(|| panic!("missing {start}"));
    let rest = &source[from..];
    &rest[..rest.find("\n}\n").unwrap_or_else(|| panic!("unclosed {start}")) + 2]
}

/// `source` without its line comments.
fn code(source: &str) -> String {
    source
        .lines()
        .map(|line| line.split_once("//").map_or(line, |(code, _)| code))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_running_image_is_refused_before_the_destination_is_cleared() {
    let map_file = code(item(MMAP, "fn map_file("));
    let clear = map_file.find("clear_for_mapping(").expect("map_file clears its destination");
    let refusal = map_file.find(".refuse_text_busy(").unwrap_or(usize::MAX);
    assert!(
        refusal < clear,
        "map_file clears the destination before it checks for a running image, so a refused MAP_FIXED loses the old mapping",
    );
}

/// The method that starts at `start`, through its closing brace in an `impl`.
fn method<'a>(source: &'a str, start: &str) -> &'a str {
    let from = source.find(start).unwrap_or_else(|| panic!("missing {start}"));
    let rest = &source[from..];
    &rest[..rest.find("\n    }\n").unwrap_or_else(|| panic!("unclosed {start}")) + 6]
}

/// The name a `let` binds to `expression`, if `source` has such a binding.
fn bound_to(source: &str, expression: &str) -> Option<String> {
    let line = source.lines().find(|line| line.contains(expression))?;
    let binding = line.trim_start().strip_prefix("let ")?.split_once('=')?.0.trim();
    binding
        .chars()
        .all(|c| c.is_alphanumeric() || c == '_')
        .then(|| binding.to_string())
}

#[test]
fn the_request_keeps_its_open_description_through_publication() {
    // A descriptor copy holds the open description, and with it the
    // description's write access, only if it shares the description's `Arc`:
    // the writer count lives in the description and drops with its last
    // holder. Descriptors are copied through `try_snapshot` since #3345, which
    // replaced the derived `Clone` that `descriptor.clone()` used.
    let file_mapping = code(item(MMAP, "fn file_mapping("));
    let signature = &file_mapping[..file_mapping.find('{').unwrap()];
    assert!(
        signature.contains("Result<(crate::ipc::fd::FileDescriptor,"),
        "file_mapping returns only the VNode and a snapshot of write access, not the open description",
    );
    // The snapshot itself is what file_mapping returns: a binding of it is
    // named once more after its `let`, in the returned tuple, so it is not
    // shadowed, consumed or rebuilt (as `FileDescriptor::new(snapshot.kind)`
    // would, with a fresh description) on the way.
    let snapshot = "descriptor.try_snapshot()";
    let returned = match bound_to(&file_mapping, snapshot) {
        Some(name) => {
            let after = &file_mapping[file_mapping.find(snapshot).unwrap()..];
            let after = &after[after.find('\n').unwrap_or(after.len())..];
            mentions(after, &name) == 1 && after.contains(&format!("Ok(({name},"))
        }
        None => file_mapping.contains(&format!("Ok(({snapshot}")),
    };
    assert!(
        returned,
        "file_mapping does not return a copy of the request's descriptor, so the open description is not held",
    );

    let fd = code(FD);
    let description = code(item(&fd, "pub(crate) struct OpenFileDescription {"));
    assert!(
        description.contains("writer: spin::Once<crate::memory::file_map::WriteOpen>"),
        "the open description no longer holds its file's write access",
    );
    let try_snapshot = code(method(
        &fd,
        "    pub(crate) fn try_snapshot(&self) -> Result<Self, i32> {\n        Ok(self.prepare_copy()",
    ));
    assert!(
        try_snapshot.contains("self.prepare_copy()?.snapshot()"),
        "FileDescriptor::try_snapshot is not the prepared snapshot",
    );
    let prepared_snapshot = code(method(&fd, "    fn snapshot(self) -> FileDescriptor {"));
    assert!(
        prepared_snapshot.contains("description: source.description.clone(),"),
        "a descriptor snapshot does not share the source's open description",
    );
    let map_file = code(item(MMAP, "fn map_file("));
    let parameters = &map_file[..map_file.find('{').unwrap()];
    assert!(
        parameters.contains("FileDescriptor"),
        "map_file does not hold the descriptor's open description while it publishes the binding",
    );
    // It keeps the descriptor to the end: the body only borrows it, so no
    // drop or move ends the description's hold before the binding is
    // published or refused.
    let held = parameters
        .split(',')
        .find(|parameter| parameter.contains("FileDescriptor"))
        .and_then(|parameter| parameter.split_once(':'))
        .and_then(|(name, _)| name.rsplit('(').next())
        .map(|name| name.trim().to_string())
        .unwrap();
    let body = &map_file[parameters.len()..];
    assert_eq!(
        mentions(body, &held),
        body.matches(&format!("&{held}")).count(),
        "map_file releases the descriptor before it publishes the binding",
    );
}

/// How many times `name` appears in `source` as a whole identifier.
fn mentions(source: &str, name: &str) -> usize {
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    source
        .match_indices(name)
        .filter(|(at, _)| {
            !source[..*at].chars().next_back().is_some_and(ident)
                && !source[at + name.len()..].chars().next().is_some_and(ident)
        })
        .count()
}
