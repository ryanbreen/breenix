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

/// The statement of `source` that contains `at`: from after the `;`, `{` or
/// `}` before it through the next `;` outside brackets.
fn statement(source: &str, at: usize) -> &str {
    let start = source[..at].rfind([';', '{', '}']).map_or(0, |i| i + 1);
    let mut depth = 0i32;
    for (i, c) in source[start..].char_indices() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ';' if depth == 0 => return &source[start..start + i + 1],
            _ => {}
        }
    }
    &source[start..]
}

/// The name `let <name> = <call>?;` or `let <name> = <call>.map_err(..)?;`
/// binds, when the only statement of `source` naming `call` has that form:
/// the bound value is the call's own success value, untouched.
fn bound_to(source: &str, call: &str) -> Option<String> {
    let at = source.find(call)?;
    if source[at + call.len()..].contains(call) {
        return None;
    }
    let statement = statement(source, at).trim();
    let (name, value) = statement.strip_prefix("let ")?.split_once('=')?;
    let name = name.trim();
    let value: String = value.chars().filter(|c| !c.is_whitespace()).collect();
    let tail = value.strip_prefix(call)?.strip_suffix(";")?;
    let plain = tail == "?";
    let mapped = tail.strip_prefix(".map_err(").is_some_and(|rest| {
        // The argument's closing parenthesis is followed only by `?`.
        let mut depth = 1;
        rest.char_indices()
            .find(|&(_, c)| {
                depth += i32::from(c == '(') - i32::from(c == ')');
                depth == 0
            })
            .is_some_and(|(i, _)| &rest[i + 1..] == "?")
    });
    let identifier = !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_');
    ((plain || mapped) && identifier).then(|| name.to_string())
}

/// How many `let` statements in `source` bind `name`.
fn bindings(source: &str, name: &str) -> usize {
    identifiers(source, name)
        .filter(|at| {
            let before = source[..*at].trim_end();
            let before = before.strip_suffix("mut").map_or(before, str::trim_end);
            before.strip_suffix("let").is_some_and(|rest| {
                !rest.ends_with(|c: char| c.is_alphanumeric() || c == '_')
            })
        })
        .count()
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
    // The descriptor is the request's own: it is bound once, from the
    // process's table, so no rebinding can put a fresh one in its place.
    let lookup = statement(&file_mapping, file_mapping.find("let descriptor").unwrap());
    assert!(
        bindings(&file_mapping, "descriptor") == 1
            && lookup.contains(".fd_table")
            && lookup.contains(".get(fd)"),
        "file_mapping does not copy the request's own descriptor, so the open description is not held",
    );
    // The snapshot itself is what file_mapping returns. Its binding holds the
    // call's success value as it is, and the name appears once more after
    // the binding, in the returned tuple. A shadowing, consuming or
    // rebuilding step (such as `FileDescriptor::new(snapshot.kind)`, which
    // has a fresh description) in the initializer or after it fails this.
    let snapshot = "descriptor.try_snapshot()";
    let returned = bound_to(&file_mapping, snapshot).is_some_and(|name| {
        let at = file_mapping.find(snapshot).unwrap();
        let after = &file_mapping[at + statement(&file_mapping[at..], 0).len()..];
        identifiers(after, &name).count() == 1 && after.contains(&format!("Ok(({name},"))
    });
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
    // It keeps the descriptor to the end: the body takes only shared borrows
    // of it, so no drop, move or `&mut` replacement ends the description's
    // hold before the binding is published or refused.
    let held = parameters
        .split(',')
        .find(|parameter| parameter.contains("FileDescriptor"))
        .and_then(|parameter| parameter.split_once(':'))
        .and_then(|(name, _)| name.rsplit('(').next())
        .map(|name| name.trim())
        .map(|name| name.strip_prefix("mut ").unwrap_or(name).trim().to_string())
        .unwrap();
    let body = &map_file[parameters.len()..];
    let uses: Vec<usize> = identifiers(body, &held).collect();
    assert!(
        !uses.is_empty()
            && uses.iter().all(|at| {
                let before = body[..*at].trim_end();
                before.ends_with('&') && !before.ends_with("&&")
            }),
        "map_file releases the descriptor before it publishes the binding",
    );
}

/// Where `name` appears in `source` as a whole identifier.
fn identifiers<'a>(source: &'a str, name: &'a str) -> impl Iterator<Item = usize> + 'a {
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    source.match_indices(name).map(|(at, _)| at).filter(move |at| {
        !source[..*at].chars().next_back().is_some_and(ident)
            && !source[at + name.len()..].chars().next().is_some_and(ident)
    })
}
