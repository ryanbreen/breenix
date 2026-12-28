#[path = "shared_coreproof/mutation_leg_mask.rs"]
mod mutation_leg_mask;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

// Key by the complete text, not its address or filename: mutations and fragments
// must get their own analysis, while identical repository snapshots can share it.
type SourceCache<T> = OnceLock<Mutex<HashMap<String, Arc<T>>>>;

fn cached_source<T>(cache: &SourceCache<T>, source: &str, build: impl FnOnce() -> T) -> Arc<T> {
    let entries = cache.get_or_init(Mutex::default);
    if let Some(value) = entries.lock().unwrap().get(source).cloned() {
        return value;
    }
    // Build without the cache lock: analysis may panic or consult other caches.
    let value = Arc::new(build());
    Arc::clone(entries.lock().unwrap().entry(source.to_owned()).or_insert(value))
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn repo_text(relative: &str) -> String {
    read_source(&repo_root().join(relative))
        .unwrap_or_else(|_| panic!("read repository file {relative}"))
}

fn read_source(path: &std::path::Path) -> std::io::Result<String> {
    static SOURCES: OnceLock<Mutex<HashMap<PathBuf, String>>> = OnceLock::new();
    let sources = SOURCES.get_or_init(Mutex::default);
    if let Some(source) = sources.lock().unwrap().get(path).cloned() {
        return Ok(source);
    }
    let source = fs::read_to_string(path)?;
    Ok(sources.lock().unwrap().entry(path.to_path_buf()).or_insert(source).clone())
}

fn rust_sources_below(relative: &str) -> &'static Vec<(PathBuf, String)> {
    fn visit(path: &std::path::Path, sources: &mut Vec<(PathBuf, String)>) {
        if path.is_dir() {
            for entry in fs::read_dir(path).expect("read source directory") {
                visit(&entry.expect("read source entry").path(), sources);
            }
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            sources.push((
                path.to_path_buf(),
                read_source(path).expect("read Rust source"),
            ));
        }
    }

    // Test mutations use private copies; the repository snapshot is read once.
    static KERNEL_SOURCES: OnceLock<Vec<(PathBuf, String)>> = OnceLock::new();
    static AARCH64_SOURCES: OnceLock<Vec<(PathBuf, String)>> = OnceLock::new();
    let sources = match relative {
        "kernel/src" => &KERNEL_SOURCES,
        "kernel/src/arch_impl/aarch64" => &AARCH64_SOURCES,
        _ => panic!("uncached source root {relative}"),
    };
    sources.get_or_init(|| {
        let mut sources = Vec::new();
        visit(&repo_root().join(relative), &mut sources);
        sources
    })
}

fn text_sources_below(relative: &str) -> &'static Vec<(String, String)> {
    fn visit(root: &std::path::Path, path: &std::path::Path, sources: &mut Vec<(String, String)>) {
        if path.is_dir() {
            for entry in fs::read_dir(path).expect("read source directory") {
                visit(root, &entry.expect("read source entry").path(), sources);
            }
        } else if let Ok(source) = read_source(path) {
            let relative = path
                .strip_prefix(root)
                .expect("source below repository root")
                .to_string_lossy()
                .into_owned();
            sources.push((relative, source));
        }
    }

    static SOURCES: OnceLock<Vec<(String, String)>> = OnceLock::new();
    assert_eq!(relative, RESUME_PC_ASSEMBLY_ROOT);
    SOURCES.get_or_init(|| {
        let root = repo_root();
        let mut sources = Vec::new();
        visit(&root, &root.join(relative), &mut sources);
        sources.sort_by(|left, right| left.0.cmp(&right.0));
        sources
    })
}

/// `raw_code_mask`, with every compiled-out core-proof mutation leg additionally
/// masked out.
///
/// Every ratchet in this file goes through `code_mask`, so extending that one
/// predicate is what keeps the treatment consistent: "live source" already meant
/// "not a comment and not a string literal", and it now also means "not a leg no
/// production build compiles". See `shared_coreproof/mutation_leg_mask.rs` for
/// how narrow the exemption is and what proves it stays that way.
fn code_mask(source: &str) -> Arc<Vec<bool>> {
    static MASKS: SourceCache<Vec<bool>> = OnceLock::new();
    cached_source(&MASKS, source, || {
        let mut mask = raw_code_mask(source).as_ref().clone();
        mutation_leg_mask::apply(source, &mut mask);
        mask
    })
}

fn raw_code_mask(source: &str) -> Arc<Vec<bool>> {
    static MASKS: SourceCache<Vec<bool>> = OnceLock::new();
    cached_source(&MASKS, source, || build_raw_code_mask(source))
}

fn build_raw_code_mask(source: &str) -> Vec<bool> {
    let bytes = source.as_bytes();
    let mut mask = vec![true; bytes.len()];
    let mut line_comment = false;
    let mut block_comment_depth = 0usize;
    let mut string = false;
    let mut character = false;
    let mut raw_string_hashes = None;
    let mut escaped = false;
    let mut index = 0usize;

    while index < bytes.len() {
        let byte = bytes[index];
        if line_comment {
            if byte == b'\n' {
                line_comment = false;
            } else {
                mask[index] = false;
            }
            index += 1;
            continue;
        }
        if block_comment_depth != 0 {
            mask[index] = false;
            if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
                mask[index + 1] = false;
                block_comment_depth += 1;
                index += 2;
            } else if byte == b'*' && bytes.get(index + 1) == Some(&b'/') {
                mask[index + 1] = false;
                block_comment_depth -= 1;
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if let Some(hashes) = raw_string_hashes {
            mask[index] = false;
            if byte == b'"'
                && bytes
                    .get(index + 1..index + 1 + hashes)
                    .is_some_and(|suffix| suffix.iter().all(|byte| *byte == b'#'))
            {
                mask[index + 1..=index + hashes].fill(false);
                raw_string_hashes = None;
                index += hashes + 1;
            } else {
                index += 1;
            }
            continue;
        }
        if string || character {
            mask[index] = false;
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if (string && byte == b'"') || (character && byte == b'\'') {
                string = false;
                character = false;
            }
            index += 1;
            continue;
        }
        if byte == b'/' && bytes.get(index + 1) == Some(&b'/') {
            mask[index] = false;
            mask[index + 1] = false;
            line_comment = true;
            index += 2;
            continue;
        }
        if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
            mask[index] = false;
            mask[index + 1] = false;
            block_comment_depth = 1;
            index += 2;
            continue;
        }
        if byte == b'r' {
            let mut quote = index + 1;
            while bytes.get(quote) == Some(&b'#') {
                quote += 1;
            }
            if bytes.get(quote) == Some(&b'"') {
                mask[index..=quote].fill(false);
                raw_string_hashes = Some(quote - index - 1);
                index = quote + 1;
                continue;
            }
        }
        if byte == b'"' {
            mask[index] = false;
            string = true;
            index += 1;
            continue;
        }
        if byte == b'\'' {
            let plain_char = bytes.get(index + 2) == Some(&b'\'');
            let escaped_char =
                bytes.get(index + 1) == Some(&b'\\') && bytes.get(index + 3) == Some(&b'\'');
            if plain_char || escaped_char {
                mask[index] = false;
                character = true;
            }
        }
        index += 1;
    }
    mask
}

fn identifier_byte(byte: u8) -> bool {
    byte == b'_' || byte.is_ascii_alphanumeric() || !byte.is_ascii()
}

fn code_offsets(source: &str, mask: &[bool], needle: &str) -> Vec<usize> {
    source
        .match_indices(needle)
        .filter_map(|(offset, _)| mask.get(offset).copied().unwrap_or(false).then_some(offset))
        .collect()
}

fn identifier_offsets(source: &str, mask: &[bool], identifier: &str) -> Vec<usize> {
    let bytes = source.as_bytes();
    source
        .match_indices(identifier)
        .filter_map(|(offset, _)| {
            let end = offset + identifier.len();
            (mask.get(offset).copied().unwrap_or(false)
                && !offset
                    .checked_sub(1)
                    .and_then(|before| bytes.get(before))
                    .is_some_and(|byte| identifier_byte(*byte))
                && !bytes.get(end).is_some_and(|byte| identifier_byte(*byte)))
            .then_some(offset)
        })
        .collect()
}

fn call_offsets(source: &str, mask: &[bool], name: &str) -> Vec<usize> {
    let bytes = source.as_bytes();
    identifier_offsets(source, mask, name)
        .into_iter()
        .filter(|offset| {
            let mut cursor = *offset + name.len();
            while cursor < bytes.len() && (!mask[cursor] || bytes[cursor].is_ascii_whitespace()) {
                cursor += 1;
            }
            bytes.get(cursor) == Some(&b'(')
        })
        .collect()
}

fn binding_offsets(source: &str, mask: &[bool], name: &str) -> Vec<usize> {
    let bytes = source.as_bytes();
    identifier_offsets(source, mask, "let")
        .into_iter()
        .filter(|let_offset| {
            let mut cursor = *let_offset + "let".len();
            while cursor < bytes.len() && (!mask[cursor] || bytes[cursor].is_ascii_whitespace()) {
                cursor += 1;
            }
            if bytes
                .get(cursor..cursor + "mut".len())
                .is_some_and(|candidate| candidate == b"mut")
                && !bytes
                    .get(cursor + "mut".len())
                    .is_some_and(|byte| identifier_byte(*byte))
            {
                cursor += "mut".len();
                while cursor < bytes.len() && (!mask[cursor] || bytes[cursor].is_ascii_whitespace())
                {
                    cursor += 1;
                }
            }

            let name_start = cursor;
            while cursor < bytes.len() && mask[cursor] && identifier_byte(bytes[cursor]) {
                cursor += 1;
            }
            &source[name_start..cursor] == name
        })
        .collect()
}

fn assigned_value_offsets(source: &str, mask: &[bool], value: &str) -> Vec<usize> {
    let bytes = source.as_bytes();
    code_offsets(source, mask, value)
        .into_iter()
        .filter(|offset| {
            let mut cursor = *offset;
            while cursor > 0 && (!mask[cursor - 1] || bytes[cursor - 1].is_ascii_whitespace()) {
                cursor -= 1;
            }
            if cursor == 0 || bytes[cursor - 1] != b'=' {
                return false;
            }
            !cursor
                .checked_sub(2)
                .and_then(|before| bytes.get(before))
                .is_some_and(|byte| matches!(byte, b'=' | b'!' | b'<' | b'>'))
        })
        .collect()
}

fn braced_block<'a>(source: &'a str, mask: &[bool], start: usize) -> Option<&'a str> {
    let bytes = source.as_bytes();
    let open = (start..bytes.len()).find(|index| mask[*index] && bytes[*index] == b'{')?;
    let mut depth = 0usize;
    for index in open..bytes.len() {
        if !mask[index] {
            continue;
        }
        match bytes[index] {
            b'{' => depth += 1,
            b'}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(&source[start..=index]);
                }
            }
            _ => {}
        }
    }
    None
}

fn normalized_code(fragment: &str) -> String {
    let mask = code_mask(fragment);
    let kept: Vec<u8> = fragment
        .bytes()
        .zip(mask.iter().copied())
        .filter_map(|(byte, code)| code.then_some(byte))
        .collect();
    String::from_utf8_lossy(&kept)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn normalized_predicate(fragment: &str) -> String {
    let mut predicate = normalized_code(fragment);
    loop {
        let without_semicolon = predicate.trim_end_matches(';').trim().to_string();
        if without_semicolon.starts_with('(') && without_semicolon.ends_with(')') {
            let mut depth = 0usize;
            let mut wraps_entire_predicate = true;
            for (offset, byte) in without_semicolon.bytes().enumerate() {
                match byte {
                    b'(' => depth += 1,
                    b')' => {
                        let Some(new_depth) = depth.checked_sub(1) else {
                            wraps_entire_predicate = false;
                            break;
                        };
                        depth = new_depth;
                        if depth == 0 && offset + 1 != without_semicolon.len() {
                            wraps_entire_predicate = false;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if wraps_entire_predicate && depth == 0 {
                predicate = without_semicolon[1..without_semicolon.len() - 1]
                    .trim()
                    .to_string();
                continue;
            }
        }
        return without_semicolon;
    }
}

fn function_body<'a>(scope: &'a str, name: &str) -> Option<&'a str> {
    let mask = code_mask(scope);
    let bytes = scope.as_bytes();
    for function in identifier_offsets(scope, &mask, "fn") {
        let mut cursor = function + 2;
        while cursor < bytes.len() && (!mask[cursor] || bytes[cursor].is_ascii_whitespace()) {
            cursor += 1;
        }
        let name_start = cursor;
        while cursor < bytes.len() && mask[cursor] && identifier_byte(bytes[cursor]) {
            cursor += 1;
        }
        if &scope[name_start..cursor] != name {
            continue;
        }
        let brace = (cursor..bytes.len()).find(|index| mask[*index] && bytes[*index] == b'{')?;
        let semicolon = (cursor..bytes.len()).find(|index| mask[*index] && bytes[*index] == b';');
        if semicolon.is_some_and(|semicolon| semicolon < brace) {
            continue;
        }
        return braced_block(scope, &mask, brace);
    }
    None
}

/// Every `fn NAME(` definition in a module, keyed by name. Names may repeat
/// (`cfg`-split, or same-named inherent methods on different types); every body
/// is kept so a check over a name covers all of them.
fn module_function_bodies(source: &str) -> BTreeMap<String, Vec<&str>> {
    let mask = code_mask(source);
    let bytes = source.as_bytes();
    let mut bodies: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for offset in identifier_offsets(source, &mask, "fn") {
        let mut cursor = offset + "fn".len();
        while cursor < bytes.len() && (!mask[cursor] || bytes[cursor].is_ascii_whitespace()) {
            cursor += 1;
        }
        let name_start = cursor;
        while cursor < bytes.len() && mask[cursor] && identifier_byte(bytes[cursor]) {
            cursor += 1;
        }
        if cursor == name_start {
            continue;
        }
        let name = &source[name_start..cursor];
        // A signature terminated by `;` (trait requirement, extern block) has no
        // body; taking the next brace would attribute a foreign body to it.
        let brace = (cursor..bytes.len()).find(|index| mask[*index] && bytes[*index] == b'{');
        let semicolon = (cursor..bytes.len()).find(|index| mask[*index] && bytes[*index] == b';');
        let Some(brace) = brace else { continue };
        if semicolon.is_some_and(|semicolon| semicolon < brace) {
            continue;
        }
        let Some(body) = braced_block(source, &mask, brace) else {
            continue;
        };
        bodies.entry(name.to_owned()).or_default().push(body);
    }
    bodies
}

// Structural ratchets below use `(repo-relative path, canonical item path)`
// plus occurrence count. Reflowing or moving code inside an item is free;
// adding, removing, relocating, or feature-gating a site changes the census.
type Anchor = (String, String);
type Census = BTreeMap<Anchor, usize>;

fn next_code(source: &str, mask: &[bool], from: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    (from..bytes.len()).find(|index| mask[*index] && !bytes[*index].is_ascii_whitespace())
}

fn previous_code(source: &str, mask: &[bool], before: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    (0..before)
        .rev()
        .find(|index| mask[*index] && !bytes[*index].is_ascii_whitespace())
}

fn preceded_by_keyword(source: &str, mask: &[bool], offset: usize, keyword: &str) -> bool {
    let bytes = source.as_bytes();
    let Some(end) = previous_code(source, mask, offset) else {
        return false;
    };
    if !identifier_byte(bytes[end]) {
        return false;
    }
    let mut start = end;
    while start > 0 && mask[start - 1] && identifier_byte(bytes[start - 1]) {
        start -= 1;
    }
    &source[start..end + 1] == keyword
}

fn header_cfg(header: &str, mask: &[bool], keyword: usize) -> String {
    let bytes = header.as_bytes();
    let mut attributes = Vec::new();
    for offset in code_offsets(header, mask, "#[cfg") {
        if offset >= keyword {
            break;
        }
        let Some(paren) = next_code(header, mask, offset + "#[cfg".len()) else {
            continue;
        };
        if bytes[paren] != b'(' {
            continue;
        }
        let mut depth = 0usize;
        for close in offset..bytes.len() {
            match bytes[close] {
                b'[' => depth += 1,
                b']' => {
                    depth -= 1;
                    if depth == 0 {
                        let compact: String = header[offset..close + 1]
                            .chars()
                            .filter(|character| !character.is_whitespace() && *character != '"')
                            .collect();
                        attributes.push(compact);
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    if attributes.is_empty() {
        return String::new();
    }
    format!("{} ", attributes.join(" "))
}

fn impl_segment(header: &str, mask: &[bool], keyword: usize) -> String {
    let kept: Vec<u8> = header.as_bytes()[keyword..]
        .iter()
        .zip(&mask[keyword..])
        .filter_map(|(byte, code)| code.then_some(*byte))
        .collect();
    let text = String::from_utf8_lossy(&kept)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    match text.find(" where ") {
        Some(clause) => text[..clause].to_owned(),
        None => text,
    }
}

fn item_segment(header: &str, mask: &[bool]) -> Option<String> {
    let bytes = header.as_bytes();
    let named = |keyword: usize, length: usize| -> Option<String> {
        let mut cursor = keyword + length;
        while cursor < bytes.len() && (!mask[cursor] || bytes[cursor].is_ascii_whitespace()) {
            cursor += 1;
        }
        let start = cursor;
        while cursor < bytes.len() && mask[cursor] && identifier_byte(bytes[cursor]) {
            cursor += 1;
        }
        (cursor > start).then(|| header[start..cursor].to_owned())
    };

    let declaration = identifier_offsets(header, mask, "fn")
        .into_iter()
        .filter_map(|offset| named(offset, "fn".len()).map(|name| (offset, format!("fn {name}"))))
        .next_back()
        .or_else(|| {
            ["impl", "mod", "trait", "struct"]
                .into_iter()
                .flat_map(|keyword| {
                    identifier_offsets(header, mask, keyword)
                        .into_iter()
                        .map(move |offset| (keyword, offset))
                })
                .max_by_key(|(_, offset)| *offset)
                .and_then(|(keyword, offset)| match keyword {
                    "impl" => Some((offset, impl_segment(header, mask, offset))),
                    _ => named(offset, keyword.len())
                        .map(|name| (offset, format!("{keyword} {name}"))),
                })
        });
    let (keyword, segment) = declaration?;
    Some(format!("{}{segment}", header_cfg(header, mask, keyword)))
}

fn item_spans(source: &str, mask: &[bool]) -> Vec<(usize, usize, String)> {
    let bytes = source.as_bytes();
    let mut spans = Vec::new();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut header = 0usize;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    for index in 0..bytes.len() {
        if !mask[index] {
            continue;
        }
        match bytes[index] {
            b'(' => paren_depth += 1,
            b')' => paren_depth = paren_depth.saturating_sub(1),
            b'[' => bracket_depth += 1,
            b']' => bracket_depth = bracket_depth.saturating_sub(1),
            b'{' => {
                stack.push((index, header));
                header = index + 1;
            }
            b'}' => {
                if let Some((open, start)) = stack.pop() {
                    if let Some(segment) = item_segment(&source[start..open], &mask[start..open]) {
                        spans.push((open, index, segment));
                    }
                }
                header = index + 1;
            }
            b';' if paren_depth == 0 && bracket_depth == 0 => header = index + 1,
            _ => {}
        }
    }
    spans
}

fn rendered_item_spans(spans: &[(usize, usize, String)]) -> Vec<(usize, usize, String)> {
    let mut ordered = spans.to_vec();
    ordered.sort_by_key(|(open, _, _)| *open);

    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut rendered = Vec::with_capacity(ordered.len());
    for (open, close, segment) in ordered {
        while stack
            .last()
            .is_some_and(|(ancestor_close, _)| *ancestor_close < open)
        {
            stack.pop();
        }
        let path = match stack.last() {
            Some((_, parent)) => format!("{parent}::{segment}"),
            None => segment,
        };
        stack.push((close, path.clone()));
        rendered.push((open, close, path));
    }

    let mut path_counts: BTreeMap<String, usize> = BTreeMap::new();
    for (_, _, path) in &rendered {
        *path_counts.entry(path.clone()).or_default() += 1;
    }
    for (_, _, path) in &mut rendered {
        if path_counts.get(path).is_some_and(|count| *count > 1) {
            path.push_str(" [duplicate item path]");
        }
    }
    rendered
}

fn item_path_at(spans: &[(usize, usize, String)], offset: usize) -> String {
    spans
        .iter()
        .filter(|(open, close, _)| *open <= offset && offset <= *close)
        .max_by_key(|(open, _, _)| *open)
        .map(|(_, _, path)| path.clone())
        .unwrap_or_default()
}

fn census_tagged<F>(sources: &[(String, String)], mut matcher: F) -> Census
where
    F: FnMut(&str, &[bool]) -> Vec<(usize, String)>,
{
    let mut census = Census::new();
    for (path, source) in sources {
        let mask = code_mask(source);
        let matches = matcher(source, &mask);
        if matches.is_empty() {
            continue;
        }
        let spans = rendered_item_spans(&item_spans(source, &mask));
        for (offset, tag) in matches {
            let mut item = item_path_at(&spans, offset);
            if !tag.is_empty() {
                item = format!("{item} => {tag}");
            }
            *census.entry((path.clone(), item)).or_default() += 1;
        }
    }
    census
}

fn census<F>(sources: &[(String, String)], mut matcher: F) -> Census
where
    F: FnMut(&str, &[bool]) -> Vec<usize>,
{
    census_tagged(sources, |source, mask| {
        matcher(source, mask)
            .into_iter()
            .map(|offset| (offset, String::new()))
            .collect()
    })
}

fn expected_census(anchors: &[(&str, &str, usize)]) -> Census {
    let mut census = Census::new();
    for (path, item, count) in anchors {
        let anchor = ((*path).to_owned(), (*item).to_owned());
        assert!(
            census.insert(anchor, *count).is_none(),
            "duplicate census anchor {path} :: {item}"
        );
    }
    census
}

fn census_diff(actual: &Census, anchors: &[(&str, &str, usize)]) -> Vec<String> {
    let expected = expected_census(anchors);
    let mut diff = Vec::new();
    for (anchor, count) in actual {
        match expected.get(anchor) {
            None => diff.push(format!(
                "+ {} :: {}  ({count} occurrences, expected none)",
                anchor.0, anchor.1
            )),
            Some(want) if want != count => diff.push(format!(
                "~ {} :: {}  (expected {want}, found {count})",
                anchor.0, anchor.1
            )),
            Some(_) => {}
        }
    }
    for (anchor, count) in &expected {
        if !actual.contains_key(anchor) {
            diff.push(format!(
                "- {} :: {}  (expected {count}, found none)",
                anchor.0, anchor.1
            ));
        }
    }
    diff
}

fn validate_census(actual: &Census, anchors: &[(&str, &str, usize)]) -> Result<(), Vec<String>> {
    let diff = census_diff(actual, anchors);
    diff.is_empty().then_some(()).ok_or(diff)
}

fn definition_span(
    source: &str,
    mask: &[bool],
    offset: usize,
    end: usize,
) -> Option<(usize, usize)> {
    let bytes = source.as_bytes();
    let keyword = previous_code(source, mask, offset)?;
    if !preceded_by_keyword(source, mask, offset, "fn") {
        return None;
    }
    let keyword = keyword + 1 - "fn".len();
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    for index in end..bytes.len() {
        if !mask[index] {
            continue;
        }
        match bytes[index] {
            b'(' => paren_depth += 1,
            b')' => paren_depth = paren_depth.checked_sub(1)?,
            b'[' => bracket_depth += 1,
            b']' => bracket_depth = bracket_depth.checked_sub(1)?,
            b'{' if paren_depth == 0 && bracket_depth == 0 => {
                return Some((keyword, index));
            }
            b';' if paren_depth == 0 && bracket_depth == 0 => return None,
            _ => {}
        }
    }
    None
}

fn definition_offsets(source: &str, mask: &[bool], name: &str) -> Vec<(usize, usize)> {
    identifier_offsets(source, mask, name)
        .into_iter()
        .filter_map(|offset| definition_span(source, mask, offset, offset + name.len()))
        .collect()
}

fn assignment_to_false(body: &str, field: &str) -> bool {
    let mask = code_mask(body);
    let bytes = body.as_bytes();

    identifier_offsets(body, &mask, field)
        .into_iter()
        .any(|offset| {
            let mut cursor = offset + field.len();
            while cursor < bytes.len() && (!mask[cursor] || bytes[cursor].is_ascii_whitespace()) {
                cursor += 1;
            }
            if bytes.get(cursor) != Some(&b'=') || bytes.get(cursor + 1) == Some(&b'=') {
                return false;
            }
            cursor += 1;
            while cursor < bytes.len() && (!mask[cursor] || bytes[cursor].is_ascii_whitespace()) {
                cursor += 1;
            }
            identifier_offsets(&body[cursor..], &mask[cursor..], "false")
                .first()
                .is_some_and(|false_offset| *false_offset == 0)
        })
}

fn validate_unblock_source(source: &str) -> Result<(), String> {
    let body = function_body(source, "unblock").ok_or_else(|| "missing fn unblock".to_string())?;
    if assignment_to_false(body, "blocked_in_syscall") {
        return Err("unblock clears blocked_in_syscall from a foreign context".to_string());
    }
    Ok(())
}

fn validate_switch_source(source: &str) -> Result<(), String> {
    let switch_body = function_body(source, "switch_to_thread")
        .ok_or_else(|| "missing fn switch_to_thread".to_string())?;
    let compact = normalized_code(switch_body).replace(' ', "");
    if !compact.contains(
        "resumes_in_kernel:thread.blocked_in_syscall||saved_context_is_kernel_frame(thread),",
    ) {
        return Err(
            "switch_to_thread does not combine blocked_in_syscall with the saved-frame term"
                .to_string(),
        );
    }
    if !compact.contains("}elseifincoming.resumes_in_kernel{resume_kernel_context(") {
        return Err(
            "switch_to_thread does not resume a kernel-saved user thread in the kernel".to_string(),
        );
    }

    let helper_body = function_body(source, "saved_context_is_kernel_frame")
        .ok_or_else(|| "missing fn saved_context_is_kernel_frame".to_string())?;
    let helper_mask = code_mask(helper_body);
    if identifier_offsets(helper_body, &helper_mask, "is_kernel_code_selector").is_empty() {
        return Err("saved-frame helper does not consult is_kernel_code_selector".to_string());
    }
    Ok(())
}

fn validate_restore_source(source: &str) -> Result<(), String> {
    let body = function_body(source, "restore_userspace_context")
        .ok_or_else(|| "missing fn restore_userspace_context".to_string())?;
    let mask = code_mask(body);
    let first_write = identifier_offsets(body, &mask, "saved_regs")
        .into_iter()
        .chain(identifier_offsets(body, &mask, "interrupt_frame"))
        .min()
        .ok_or_else(|| "restore_userspace_context has no context writes".to_string())?;

    let guarded_check = identifier_offsets(body, &mask, "if")
        .into_iter()
        .find_map(|if_offset| {
            let block = braced_block(body, &mask, if_offset)?;
            let open = block.find('{')?;
            let condition = &block[..open];
            let condition_mask = code_mask(condition);
            if identifier_offsets(condition, &condition_mask, "is_kernel_code_selector").is_empty()
            {
                return None;
            }
            let normalized_block = normalized_code(block);
            normalized_block
                .contains("return Err(RestoreError::KernelFrame)")
                .then_some((if_offset, block))
        })
        .ok_or_else(|| {
            "restore_userspace_context lacks a guarded RestoreError::KernelFrame return".to_string()
        })?;

    let block_mask = code_mask(guarded_check.1);
    let kernel_frame_offset = identifier_offsets(guarded_check.1, &block_mask, "KernelFrame")
        .first()
        .copied()
        .ok_or_else(|| "missing RestoreError::KernelFrame".to_string())?;
    if guarded_check.0 >= first_write || guarded_check.0 + kernel_frame_offset >= first_write {
        return Err("kernel-frame guard appears after context writes".to_string());
    }
    Ok(())
}

fn validate_routing_matches_enforcement(
    routing_source: &str,
    enforcement_source: &str,
) -> Result<(), String> {
    // The helper's body is the predicate, over the scheduler row it is handed.
    let routing = function_body(routing_source, "saved_context_is_kernel_frame")
        .ok_or_else(|| "missing fn saved_context_is_kernel_frame".to_string())?;
    let routing_predicate = normalized_predicate(&routing[1..routing.len() - 1]);

    let enforcement = function_body(enforcement_source, "restore_userspace_context")
        .ok_or_else(|| "missing fn restore_userspace_context".to_string())?;
    let enforcement_mask = code_mask(enforcement);
    let enforcement_predicate = identifier_offsets(enforcement, &enforcement_mask, "if")
        .into_iter()
        .find_map(|if_offset| {
            let block = braced_block(enforcement, &enforcement_mask, if_offset)?;
            let open = block.find('{')?;
            let condition = &block["if".len()..open];
            let condition_mask = code_mask(condition);
            if identifier_offsets(condition, &condition_mask, "is_kernel_code_selector").is_empty()
                || !normalized_code(block).contains("return Err(RestoreError::KernelFrame)")
            {
                return None;
            }
            Some(normalized_predicate(condition))
        })
        .ok_or_else(|| {
            "restore_userspace_context lacks the guarded RestoreError::KernelFrame predicate"
                .to_string()
        })?;

    if routing_predicate != enforcement_predicate {
        return Err(format!(
            "routing predicate `{routing_predicate}` does not match enforcement predicate `{enforcement_predicate}`"
        ));
    }
    Ok(())
}

/// The braced body of the `pattern => { ... }` match arm in `scope`.
fn match_arm_block<'a>(scope: &'a str, pattern: &str) -> Option<&'a str> {
    let mask = code_mask(scope);
    let at = code_offsets(scope, &mask, pattern).into_iter().next()?;
    let arrow = at + scope[at..].find("=>")?;
    let bytes = scope.as_bytes();
    let open = (arrow + 2..bytes.len()).find(|offset| mask[*offset] && !bytes[*offset].is_ascii_whitespace())?;
    if bytes[open] != b'{' {
        return None;
    }
    braced_block(scope, &mask, open)
}

/// `source` with `old` replaced by `new` inside the body of `fn function`
/// only, for mutating one function of the real source.
fn mutate_function(source: &str, function: &str, old: &str, new: &str) -> String {
    let body = function_body(source, function)
        .unwrap_or_else(|| panic!("no fn {function} in the source under test"));
    assert_eq!(body.matches(old).count(), 1, "mutation anchor in fn {function}: {old}");
    let start = body.as_ptr() as usize - source.as_ptr() as usize;
    format!(
        "{}{}{}",
        &source[..start],
        body.replacen(old, new, 1),
        &source[start + body.len()..]
    )
}

/// Offsets, in `compact`, of each needle, in the order given; an error names
/// the first needle missing or out of order.
fn ordered_in(compact: &str, needles: &[&str], what: &str) -> Result<(), String> {
    let mut last = 0usize;
    for needle in needles {
        let at = compact[last..]
            .find(needle)
            .map(|offset| last + offset)
            .ok_or_else(|| format!("{what}: `{needle}` missing or out of order"))?;
        last = at + needle.len();
    }
    Ok(())
}

/// The interrupt-return switch saves and restores thread contexts in the
/// scheduler rows and takes PROCESS_MANAGER in two places only (#1635): to
/// fill a thread's empty page-table root cache (`dispatch_root`, after it
/// found the cache empty), and to deliver a signal
/// (`deliver_signals_on_user_return`, reached only when the thread's
/// return-work hint is set). A busy lock at the first rolls the switch back
/// and retries it; the stop check before the switch also waits on the hint.
fn validate_dispatch_takes_no_process_manager(source: &str) -> Result<(), String> {
    const ACQUISITIONS: [&str; 4] = ["try_manager", "poll_manager", "manager", "with_process_manager"];
    for name in [
        "check_need_resched_and_switch",
        "switch_to_thread",
        "save_current_thread_context",
        "save_kernel_context",
        "save_kthread_context",
        "save_thread_frame",
        "saved_context_is_kernel_frame",
        "resume_kernel_context",
        "restore_userspace_thread_context",
        "setup_first_userspace_entry",
        "refuse_user_dispatch",
        "check_and_deliver_signals_for_current_thread",
        "deliver_signals_on_user_return",
    ] {
        let body = function_body(source, name).ok_or_else(|| format!("missing fn {name}"))?;
        let mask = code_mask(body);
        for acquisition in ACQUISITIONS {
            if !call_offsets(body, &mask, acquisition).is_empty() {
                return Err(format!("{name} takes the process manager through {acquisition}()"));
            }
        }
    }

    let check = function_body(source, "check_need_resched_and_switch")
        .ok_or_else(|| "missing fn check_need_resched_and_switch".to_string())?;
    let compact_check = normalized_code(check).replace(' ', "");
    ordered_in(
        &compact_check,
        &[
            "&&crate::per_cpu::current_thread().is_some_and(|thread|thread.signals.mirror.stop_possible())",
            "hold_stopped_thread_on_interrupt_return_or_busy(",
        ],
        "the interrupt-return stop check is not gated on a possible stop",
    )?;

    let root = function_body(source, "dispatch_root")
        .ok_or_else(|| "missing fn dispatch_root".to_string())?;
    let root_mask = code_mask(root);
    let compact_root = normalized_code(root).replace(' ', "");
    ordered_in(
        &compact_root,
        &[
            "ifcached!=0{returnOk(cached);}",
            "letmutmanager_guard=crate::process::poll_manager().ok_or(RootRefusal::ManagerBusy)?;",
        ],
        "dispatch_root does not take the process manager only on an empty cache",
    )?;
    if call_offsets(root, &root_mask, "poll_manager").len() != 1
        || ["try_manager", "manager", "with_process_manager"]
            .iter()
            .any(|name| !call_offsets(root, &root_mask, name).is_empty())
    {
        return Err("dispatch_root acquires the process manager more than once".to_string());
    }

    let refuse = function_body(source, "refuse_user_dispatch")
        .ok_or_else(|| "missing fn refuse_user_dispatch".to_string())?;
    let busy = match_arm_block(refuse, "RootRefusal::ManagerBusy")
        .ok_or_else(|| "refuse_user_dispatch has no busy-lock arm".to_string())?;
    let compact_busy = normalized_code(busy).replace(' ', "");
    ordered_in(
        &compact_busy,
        &[
            "scheduler::abort_dispatch_and_resume(thread_id,resume_thread_id);",
            "scheduler::set_resched_wanted();",
            "scheduler::retry_after_interrupts_x86();",
        ],
        "a busy lock does not roll the switch back and retry it",
    )?;
    if compact_busy.contains("switch_to_idle") || compact_busy.contains("setup_idle_return") {
        return Err("a busy lock completes the switch instead of rolling it back".to_string());
    }

    let restore = function_body(source, "restore_userspace_thread_context")
        .ok_or_else(|| "missing fn restore_userspace_thread_context".to_string())?;
    let compact_restore = normalized_code(restore).replace(' ', "");
    if !compact_restore.contains(".map(|()|(thread.kernel_stack_top,thread.needs_user_return_check()))")
        || compact_restore.matches("deliver_signals_on_user_return(").count() != 1
        || !compact_restore.contains("ifreturn_work{deliver_signals_on_user_return(")
    {
        return Err("dispatch signal delivery is not gated on the return-work hint".to_string());
    }
    let no_switch = function_body(source, "check_and_deliver_signals_for_current_thread")
        .ok_or_else(|| "missing fn check_and_deliver_signals_for_current_thread".to_string())?;
    let compact_no_switch = normalized_code(no_switch).replace(' ', "");
    ordered_in(
        &compact_no_switch,
        &[
            "ifcrate::per_cpu::current_thread().is_some_and(|thread|!thread.needs_user_return_check()){return;}",
            "deliver_signals_on_user_return(",
        ],
        "no-switch signal delivery is not gated on the return-work hint",
    )?;
    Ok(())
}

/// Offsets of `return` statements written directly in a function body,
/// outside every inner block: a return no condition guards.
fn unconditional_returns(body: &str) -> Vec<usize> {
    let mask = code_mask(body);
    let bytes = body.as_bytes();
    let mut depth = 0usize;
    let mut depths = vec![0usize; bytes.len()];
    for index in 0..bytes.len() {
        if mask[index] && bytes[index] == b'{' {
            depth += 1;
        }
        depths[index] = depth;
        if mask[index] && bytes[index] == b'}' {
            depth = depth.saturating_sub(1);
        }
    }
    identifier_offsets(body, &mask, "return")
        .into_iter()
        .filter(|offset| depths[*offset] == 1)
        .collect()
}

/// A due timer signal reaches its user handler without PROCESS_MANAGER
/// (#1635), and the path that does it is live: the interrupt return in
/// `context_switch.rs` and the syscall return go through
/// `deliver_current_lockless` and act on its answer, the syscall return
/// without a POSIX timer claim, which tries the timer table lock; it calls
/// `deliver_timer_signal_lockless`, whose interval-timer and POSIX-timer
/// arms each write the handler frame and report the delivery, the POSIX arm
/// committing its claim only after the frame is written; no return in any
/// of them is unconditional; and none takes the lock.
fn validate_timer_delivery_takes_no_process_manager(
    source: &str,
    context_switch: &str,
) -> Result<(), String> {
    const ACQUISITIONS: [&str; 4] = ["try_manager", "poll_manager", "manager", "with_process_manager"];
    for (name, callee) in [
        ("deliver_timer_signal_on_syscall_return", Some("deliver_current_lockless")),
        ("deliver_current_timer_signal_lockless", Some("deliver_current_lockless")),
        ("deliver_current_lockless", Some("deliver_timer_signal_lockless")),
        ("deliver_timer_signal_lockless", None),
    ] {
        let body = function_body(source, name).ok_or_else(|| format!("missing fn {name}"))?;
        let mask = code_mask(body);
        for acquisition in ACQUISITIONS {
            if !call_offsets(body, &mask, acquisition).is_empty() {
                return Err(format!("{name} takes the process manager through {acquisition}()"));
            }
        }
        if let Some(callee) = callee {
            if call_offsets(body, &mask, callee).len() != 1 {
                return Err(format!("{name} does not deliver through {callee}()"));
            }
        }
        if !unconditional_returns(body).is_empty() {
            return Err(format!("{name} returns before it delivers, whatever is due"));
        }
    }

    let syscall_adapter = function_body(source, "deliver_timer_signal_on_syscall_return")
        .ok_or_else(|| "missing fn deliver_timer_signal_on_syscall_return".to_string())?;
    ordered_in(
        &normalized_code(syscall_adapter).replace(' ', ""),
        &[
            "if!deliver_current_lockless(thread_id,&mutuser_return,&mutregs,false){returnfalse;}",
            "frame.rip=user_return.rip;",
            "true}",
        ],
        "the syscall-return adapter does not act on the lockless delivery",
    )?;

    let leaf = function_body(source, "deliver_timer_signal_lockless")
        .ok_or_else(|| "missing fn deliver_timer_signal_lockless".to_string())?;
    let compact_leaf = normalized_code(leaf).replace(' ', "");
    if !compact_leaf.ends_with("claim.commit();true}") {
        return Err("deliver_timer_signal_lockless does not end by committing a delivery".to_string());
    }
    ordered_in(
        &compact_leaf,
        &[
            "let(Some(action),Some(alt))=(mirror.action(sig),mirror.alt_stack())else{returnfalse;};",
            "ifitimer!=0{",
            "ifsignals.timer_pending.fetch_and(!bit,Ordering::AcqRel)&bit==0{returnfalse;}",
            "letmuttarget=LocklessTarget{signals,thread_id,info:SigInfo::kernel(),alt};",
            "letinstalled=install_user_handler_x86_64(&muttarget,user_return,saved_regs,sig,action.handler,&action);",
            "ifinstalled.is_err(){signals.timer_pending.fetch_or(bit,Ordering::AcqRel);returnfalse;}returntrue;}",
            "letSome(claim)=timers.and_then(|timers|timers.posix.try_claim_due(signals,bit))else{returnfalse;};",
            "letmuttarget=LocklessTarget{signals,thread_id,info:claim.info(),alt};",
            "letinstalled=install_user_handler_x86_64(&muttarget,user_return,saved_regs,sig,action.handler,&action);",
            "ifinstalled.is_err(){returnfalse;}claim.commit();true}",
        ],
        "deliver_timer_signal_lockless does not write and report both timer deliveries",
    )?;

    // E2.9: the interrupt return writes no frame; the return-to-user
    // continuation tries the lockless delivery before PROCESS_MANAGER.
    let continuation = function_body(context_switch, "deliver_x86")
        .ok_or_else(|| "missing fn deliver_x86 in signal/user_work.rs".to_string())?;
    ordered_in(
        &normalized_code(continuation).replace(' ', ""),
        &[
            "ifdelivery::deliver_current_timer_signal_lockless(thread_id,&mutuser_return,&mutuser.regs){apply_x86(user,&user_return);returnfalse;}",
            "crate::process::manager()",
        ],
        "the return-to-user continuation takes the process manager before the lockless timer delivery",
    )
}

/// The mirror's reader gives up after a bounded number of attempts rather
/// than wait for its writer, the PROCESS_MANAGER holder, whose vCPU can stop
/// mid-write (#1635): nothing in `impl SignalMirror` loops without a bound.
fn validate_signal_mirror_reader_is_bounded(source: &str) -> Result<(), String> {
    let mask = code_mask(source);
    let at = code_offsets(source, &mask, "impl SignalMirror {");
    let [at] = at.as_slice() else {
        return Err("expected one `impl SignalMirror` block".to_string());
    };
    let block = braced_block(source, &mask, *at).ok_or_else(|| "unclosed impl SignalMirror".to_string())?;
    let block_mask = code_mask(block);
    for keyword in ["loop", "while"] {
        if !identifier_offsets(block, &block_mask, keyword).is_empty() {
            return Err(format!("impl SignalMirror has an unbounded `{keyword}`"));
        }
    }
    if !normalized_code(block)
        .replace(' ', "")
        .contains("fntry_read<T>(&self,read:implFn()->T)->Option<T>{")
    {
        return Err("the mirror reader cannot report that it gave up".to_string());
    }
    let read = function_body(block, "try_read").ok_or_else(|| "missing fn try_read".to_string())?;
    ordered_in(
        &normalized_code(read).replace(' ', ""),
        &[
            "for_in0..READ_ATTEMPTS{",
            "returnSome(value);",
            "None}",
        ],
        "the mirror reader is not a bounded attempt that can give up",
    )
}

/// The syscall return offers a due timer signal to the lockless delivery
/// before it takes PROCESS_MANAGER, and returns when that delivered it.
fn validate_syscall_return_delivers_timer_signal_first(source: &str) -> Result<(), String> {
    let body = function_body(source, "deliver_signals_on_syscall_return")
        .ok_or_else(|| "missing fn deliver_signals_on_syscall_return".to_string())?;
    let compact = normalized_code(body).replace(' ', "");
    ordered_in(
        &compact,
        &[
            "ifcrate::signal::delivery::deliver_timer_signal_on_syscall_return(current_thread_id,frame){returnfalse;}",
            "crate::process::try_manager()",
        ],
        "the syscall return takes the process manager before the lockless timer delivery",
    )
}

fn validate_first_run_dispatch_has_no_logging(source: &str) -> Result<(), String> {
    fn log_path_offsets(scope: &str) -> Vec<usize> {
        let mask = code_mask(scope);
        let bytes = scope.as_bytes();
        identifier_offsets(scope, &mask, "log")
            .into_iter()
            .filter(|offset| {
                let mut cursor = *offset + "log".len();
                while cursor < bytes.len() && (!mask[cursor] || bytes[cursor].is_ascii_whitespace())
                {
                    cursor += 1;
                }
                bytes.get(cursor..cursor + 2) == Some(b"::")
            })
            .collect()
    }

    let restore = function_body(source, "restore_userspace_thread_context")
        .ok_or_else(|| "missing fn restore_userspace_thread_context".to_string())?;
    let restore_mask = code_mask(restore);
    let first_run = identifier_offsets(restore, &restore_mask, "if")
        .into_iter()
        .find_map(|if_offset| {
            let block = braced_block(restore, &restore_mask, if_offset)?;
            let open = block.find('{')?;
            (normalized_predicate(&block["if".len()..open]) == "!has_started").then_some(block)
        })
        .ok_or_else(|| "restore has no if !has_started block".to_string())?;
    let first_run_mask = code_mask(first_run);
    let installed_offset = identifier_offsets(first_run, &first_run_mask, "Installed")
        .first()
        .copied()
        .ok_or_else(|| "first-run block has no Installed arm".to_string())?;
    let installed_arm = braced_block(first_run, &first_run_mask, installed_offset)
        .ok_or_else(|| "Installed arm has no block".to_string())?;
    let installed_end = installed_offset + installed_arm.len();
    if log_path_offsets(first_run)
        .into_iter()
        .any(|offset| offset < installed_offset || offset >= installed_end)
    {
        return Err("first-run dispatch logs outside the Installed arm".to_string());
    }

    let setup = function_body(source, "setup_first_userspace_entry")
        .ok_or_else(|| "missing fn setup_first_userspace_entry".to_string())?;
    let setup_mask = code_mask(setup);
    let ring3_commit = identifier_offsets(setup, &setup_mask, "user_code_selector")
        .first()
        .copied()
        .ok_or_else(|| "first userspace entry has no ring-3 commit".to_string())?;
    if log_path_offsets(setup)
        .into_iter()
        .any(|offset| offset < ring3_commit)
    {
        return Err("first userspace setup logs before the ring-3 commit".to_string());
    }

    Ok(())
}

fn validate_first_userspace_entry_source(source: &str) -> Result<(), String> {
    let setup = function_body(source, "setup_first_userspace_entry")
        .ok_or_else(|| "missing fn setup_first_userspace_entry".to_string())?;
    let setup_mask = code_mask(setup);
    let ring3_commit = identifier_offsets(setup, &setup_mask, "user_code_selector")
        .first()
        .copied()
        .ok_or_else(|| "first userspace entry has no ring-3 commit".to_string())?;
    for install in ["set_next_cr3", "update_tss_rsp0"] {
        let install_offset = identifier_offsets(setup, &setup_mask, install)
            .first()
            .copied()
            .ok_or_else(|| format!("first userspace entry does not call {install}"))?;
        if install_offset > ring3_commit {
            return Err(format!(
                "first userspace entry calls {install} after the ring-3 commit"
            ));
        }
    }
    if identifier_offsets(setup, &setup_mask, "Aborted")
        .into_iter()
        .any(|offset| offset > ring3_commit)
    {
        return Err("first userspace entry can abort after the ring-3 commit".to_string());
    }

    let restore = function_body(source, "restore_userspace_thread_context")
        .ok_or_else(|| "missing fn restore_userspace_thread_context".to_string())?;
    let restore_mask = code_mask(restore);
    let installed_offset = identifier_offsets(restore, &restore_mask, "Installed")
        .first()
        .copied()
        .ok_or_else(|| "first-entry restore has no Installed arm".to_string())?;
    let installed_arm = braced_block(restore, &restore_mask, installed_offset)
        .ok_or_else(|| "Installed arm has no block".to_string())?;
    let normalized_restore = normalized_code(restore);
    if normalized_restore
        .matches("thread.has_started = true;")
        .count()
        != 1
        || !normalized_code(installed_arm).contains("thread.has_started = true;")
    {
        return Err("has_started is not committed only in the Installed arm".to_string());
    }

    let aborted_offset = identifier_offsets(restore, &restore_mask, "Aborted")
        .first()
        .copied()
        .ok_or_else(|| "first-entry restore has no Aborted arm".to_string())?;
    let aborted_arm = braced_block(restore, &restore_mask, aborted_offset)
        .ok_or_else(|| "Aborted arm has no block".to_string())?;
    let normalized_abort = normalized_code(aborted_arm);
    for required in [
        "scheduler::abort_dispatch_and_resume(thread_id, resume_thread_id);",
        "scheduler::set_resched_wanted();",
    ] {
        if !normalized_abort.contains(required) {
            return Err(format!("Aborted arm is missing {required}"));
        }
    }
    let aborted_mask = code_mask(aborted_arm);
    if !identifier_offsets(aborted_arm, &aborted_mask, "setup_idle_return").is_empty() {
        return Err("Aborted arm parks the CPU in idle".to_string());
    }
    if !identifier_offsets(aborted_arm, &aborted_mask, "interrupt_frame").is_empty() {
        return Err("Aborted arm touches the interrupt return frame".to_string());
    }
    Ok(())
}

/// A user thread switched out inside the kernel resumes on its process's page
/// tables: `resume_kernel_context` resolves the root once, through
/// `dispatch_root`, before it writes the return frame, the saved registers or
/// CR3, returns with nothing written when the root cannot be had, and every
/// CR3 use consumes that one resolved value.
fn validate_blocked_syscall_dispatch_resolves_cr3(source: &str) -> Result<(), String> {
    let switch = function_body(source, "switch_to_thread")
        .ok_or_else(|| "missing fn switch_to_thread".to_string())?;
    if !normalized_code(switch).replace(' ', "").contains(
        "}elseifincoming.resumes_in_kernel{resume_kernel_context(thread_id,resume_thread_id,incoming.cached_root,saved_regs,interrupt_frame,);",
    ) {
        return Err("switch_to_thread has no blocked-in-syscall dispatch branch".to_string());
    }
    let body = function_body(source, "resume_kernel_context")
        .ok_or_else(|| "missing fn resume_kernel_context".to_string())?;
    let compact = normalized_code(body).replace(' ', "");
    const RESOLVE: &str = "letroot=matchdispatch_root(thread_id,cached_root){Ok(root)=>root,Err(refusal)=>{refuse_user_dispatch(thread_id,resume_thread_id,refusal,true,interrupt_frame);return;}};";
    let resolve = compact
        .find(RESOLVE)
        .ok_or_else(|| "blocked-in-syscall dispatch does not bind the resolved root up front".to_string())?;
    if compact.matches("dispatch_root(").count() != 1 {
        return Err("blocked-in-syscall dispatch must resolve the root exactly once".to_string());
    }
    for write in ["saved_regs.", "interrupt_frame.as_mut()", "Cr3::write(", "set_next_cr3("] {
        let first = compact
            .find(write)
            .ok_or_else(|| format!("blocked-in-syscall dispatch has no `{write}`"))?;
        if first < resolve + RESOLVE.len() {
            return Err(format!("`{write}` occurs before the root is resolved"));
        }
    }
    if compact.matches("Cr3::write(").count() != 1
        || compact.matches("set_next_cr3(root)").count() != 1
        || compact.matches("set_next_cr3(").count() != 1
        || compact.matches("PhysAddr::new(root)").count() != 1
        || compact.contains("cr3_value")
        || compact.contains("find_process")
    {
        return Err("blocked-in-syscall CR3 uses do not all consume the resolved value".to_string());
    }
    validate_dispatch_root_fails_closed(source)?;
    validate_refused_user_dispatch_recovers(source)
}

/// `dispatch_root` refuses an unpublished row before it resolves the root,
/// and fails closed on a row with no page table: counted, logged once, the
/// process-owned thread terminated. Only a resolved root is cached.
fn validate_dispatch_root_fails_closed(source: &str) -> Result<(), String> {
    let body = function_body(source, "dispatch_root")
        .ok_or_else(|| "missing fn dispatch_root".to_string())?;
    let mask = code_mask(body);
    let compact = normalized_code(body).replace(' ', "");
    if compact.matches("refuse_unpublished_dispatch(").count() != 1 {
        return Err("dispatch_root must refuse unpublished rows exactly once".to_string());
    }
    ordered_in(
        &compact,
        &[
            "ifrefuse_unpublished_dispatch(process,thread_id,pid.as_u64()){returnErr(RootRefusal::Unpublished);}",
            "letSome(root)=process.cr3_value()else{",
            "scheduler::with_thread_mut(thread_id,|thread|thread.set_dispatch_root(root));",
            "Ok(root)",
        ],
        "dispatch_root does not refuse unpublished rows before resolving and caching the root",
    )?;
    let else_offset = code_offsets(body, &mask, "else")
        .into_iter()
        .find(|offset| normalized_code(&body[..*offset]).replace(' ', "").ends_with("letSome(root)=process.cr3_value()"))
        .ok_or_else(|| "process CR3 resolution has no unavailable arm".to_string())?;
    let no_cr3_arm = braced_block(body, &mask, else_offset)
        .ok_or_else(|| "process CR3 resolution has no unavailable arm".to_string())?;
    let no_cr3_mask = code_mask(no_cr3_arm);
    let compact_arm = normalized_code(no_cr3_arm).replace(' ', "");
    let diagnostic_guard = identifier_offsets(no_cr3_arm, &no_cr3_mask, "if")
        .into_iter()
        .filter_map(|offset| braced_block(no_cr3_arm, &no_cr3_mask, offset))
        .find(|block| normalized_code(block).replace(' ', "").starts_with(
            "if!USERSPACE_DISPATCH_NO_CR3_LOGGED.swap(true,Ordering::Relaxed){"
        ))
        .ok_or_else(|| "unavailable CR3 arm lacks the diagnostic one-shot guard".to_string())?;
    if !compact_arm.contains("USERSPACE_DISPATCH_NO_CR3_REFUSED.fetch_add")
        || diagnostic_guard.split_whitespace().collect::<String>() !=
            "if!USERSPACE_DISPATCH_NO_CR3_LOGGED.swap(true,Ordering::Relaxed){DiagLine::new().text(\"[PMGUARD]no-cr3dispatchrefusedtid=\").number(thread_id).text(\"pid=\").number(pid.as_u64()).text(\"\\n\").write();}"
    {
        return Err("unavailable CR3 arm lacks the guarded atomic diagnostic line".to_string());
    }
    ordered_in(
        &compact_arm,
        &[
            "ifletSome(refmutthread)=process.main_thread{thread.set_terminated();}",
            "returnErr(RootRefusal::NoRoot);",
        ],
        "unavailable CR3 arm does not terminate the process-owned thread and refuse",
    )
}

/// What a refused user-thread dispatch does: a row still being published goes
/// back to the queue, retry-only, with the CPU sent to idle; a thread with no
/// address space is terminated and the CPU sent to idle.
fn validate_refused_user_dispatch_recovers(source: &str) -> Result<(), String> {
    let body = function_body(source, "refuse_user_dispatch")
        .ok_or_else(|| "missing fn refuse_user_dispatch".to_string())?;
    let unpublished = match_arm_block(body, "RootRefusal::Unpublished")
        .ok_or_else(|| "refuse_user_dispatch has no unpublished-row arm".to_string())?;
    if !identifier_offsets(unpublished, &code_mask(unpublished), "set_terminated").is_empty() {
        return Err("unpublished-row recovery is not retry-only".to_string());
    }
    ordered_in(
        &normalized_code(unpublished).replace(' ', ""),
        &[
            "scheduler::set_resched_wanted();",
            "setup_idle_return(interrupt_frame);",
            "scheduler::switch_to_idle();",
            "scheduler::requeue_refused_dispatch(thread_id);",
            "crate::memory::process_memory::switch_to_kernel_page_table();",
        ],
        "unpublished-row recovery",
    )?;
    let no_root = match_arm_block(body, "RootRefusal::NoRoot")
        .ok_or_else(|| "refuse_user_dispatch has no missing-root arm".to_string())?;
    ordered_in(
        &normalized_code(no_root).replace(' ', ""),
        &[
            "scheduler::with_thread_mut(thread_id,|thread|thread.set_terminated());",
            "scheduler::set_resched_wanted();",
            "setup_idle_return(interrupt_frame);",
            "scheduler::switch_to_idle();",
            "crate::memory::process_memory::switch_to_kernel_page_table();",
        ],
        "unavailable CR3 recovery",
    )
}

fn validate_no_cr3_dispatch_fails_closed(source: &str) -> Result<(), String> {
    let restore = function_body(source, "restore_userspace_thread_context")
        .ok_or_else(|| "missing fn restore_userspace_thread_context".to_string())?;
    let restore_mask = code_mask(restore);
    let cr3_writes = identifier_offsets(restore, &restore_mask, "set_next_cr3");
    if cr3_writes.len() != 1 {
        return Err(format!(
            "restore must publish exactly one next CR3, found {}",
            cr3_writes.len()
        ));
    }
    let compact = normalized_code(restore).replace(' ', "");
    ordered_in(
        &compact,
        &[
            "letroot=matchdispatch_root(thread_id,cached_root){Ok(root)=>root,Err(refusal)=>{refuse_user_dispatch(thread_id,resume_thread_id,refusal,false,interrupt_frame);return;}};",
            "setup_first_userspace_entry(thread_id,root,",
            "crate::per_cpu::set_next_cr3(root);",
        ],
        "normal userspace restore does not resolve the root, refusing with a return, before it installs or publishes it",
    )?;
    if compact.contains("cr3_value") || compact.contains("find_process") || compact.contains("Cr3::write(") {
        return Err("normal userspace restore resolves CR3 other than through dispatch_root".to_string());
    }
    validate_dispatch_root_fails_closed(source)?;
    validate_refused_user_dispatch_recovers(source)
}

fn validate_fault_idle_return_source(source: &str) -> Result<(), String> {
    fn inline_rsp_outputs(body: &str) -> Vec<String> {
        let mask = code_mask(body);
        let mut outputs = Vec::new();
        for (literal_offset, literal) in body.match_indices("\"mov {}, rsp\"") {
            let after_literal = literal_offset + literal.len();
            let tail = &body[after_literal..];
            let tail_mask = &mask[after_literal..];
            let Some(out_offset) = identifier_offsets(tail, tail_mask, "out").first().copied()
            else {
                continue;
            };
            let after_out = after_literal + out_offset + "out".len();
            let reg_tail = &body[after_out..];
            let reg_mask = &mask[after_out..];
            let Some(reg_offset) = identifier_offsets(reg_tail, reg_mask, "reg")
                .first()
                .copied()
            else {
                continue;
            };
            let mut cursor = after_out + reg_offset + "reg".len();
            while cursor < body.len()
                && (!mask[cursor] || !identifier_byte(body.as_bytes()[cursor]))
            {
                cursor += 1;
            }
            let start = cursor;
            while cursor < body.len() && mask[cursor] && identifier_byte(body.as_bytes()[cursor]) {
                cursor += 1;
            }
            if cursor > start {
                outputs.push(body[start..cursor].to_string());
            }
        }
        outputs
    }

    fn reject_private_idle_stack(name: &str, body: &str) -> Result<(), String> {
        let mask = code_mask(body);
        if !identifier_offsets(body, &mask, "kernel_stack_top").is_empty() {
            return Err(format!(
                "{name} computes an idle stack from kernel_stack_top"
            ));
        }
        for output in inline_rsp_outputs(body) {
            for stack_pointer in identifier_offsets(body, &mask, "stack_pointer") {
                let end = (stack_pointer..body.len())
                    .find(|offset| mask[*offset] && body.as_bytes()[*offset] == b';')
                    .unwrap_or(body.len());
                let statement = &body[stack_pointer..end];
                let statement_mask = code_mask(statement);
                if statement.contains('=')
                    && !identifier_offsets(statement, &statement_mask, &output).is_empty()
                {
                    return Err(format!(
                        "{name} derives its idle stack from the exception RSP"
                    ));
                }
            }
        }
        Ok(())
    }

    // A handler returns to idle either itself, through one setup_idle_return,
    // or through the fault-termination helper, which must then do so once.
    const TERMINATION_HELPER: &str = "end_faulting_user_thread";
    for handler in ["page_fault_handler", "general_protection_fault_handler"] {
        let body = function_body(source, handler).ok_or_else(|| format!("missing fn {handler}"))?;
        let mask = code_mask(body);
        let direct = identifier_offsets(body, &mask, "setup_idle_return").len();
        let via_helper = !identifier_offsets(body, &mask, TERMINATION_HELPER).is_empty();
        if direct > 1 || (direct == 0 && !via_helper) {
            return Err(format!(
                "{handler} does not use the shared idle-return helper"
            ));
        }
        reject_private_idle_stack(handler, body)?;
        if via_helper {
            let helper = function_body(source, TERMINATION_HELPER)
                .ok_or_else(|| format!("missing fn {TERMINATION_HELPER}"))?;
            let helper_mask = code_mask(helper);
            if identifier_offsets(helper, &helper_mask, "setup_idle_return").len() != 1 {
                return Err(format!(
                    "{TERMINATION_HELPER} does not use the shared idle-return helper"
                ));
            }
            reject_private_idle_stack(TERMINATION_HELPER, helper)?;
        }
    }
    Ok(())
}

#[test]
fn unblock_preserves_blocked_syscall_context_ownership() {
    let source = repo_text("kernel/src/task/scheduler.rs");
    assert_eq!(validate_unblock_source(&source), Ok(()));
}

#[test]
fn unblock_validator_rejects_foreign_flag_clear() {
    let synthetic = r#"
        fn unblock(&mut self, thread_id: u64) {
            if let Some(thread) = self.get_thread_mut(thread_id) {
                thread.set_ready();
                thread.blocked_in_syscall = false;
            }
        }
    "#;
    assert!(validate_unblock_source(synthetic).is_err());
}

#[test]
fn switch_dispatches_saved_kernel_frames_to_kernel_resume() {
    let source = repo_text("kernel/src/interrupts/context_switch.rs");
    assert_eq!(validate_switch_source(&source), Ok(()));
}

#[test]
fn switch_validator_rejects_flag_only_dispatch() {
    let source = repo_text("kernel/src/interrupts/context_switch.rs");
    let mutant = mutate_function(
        &source,
        "switch_to_thread",
        "thread.blocked_in_syscall || saved_context_is_kernel_frame(thread)",
        "thread.blocked_in_syscall",
    );
    assert!(validate_switch_source(&mutant).is_err());
}

#[test]
fn restore_rejects_kernel_frames_before_context_writes() {
    let source = repo_text("kernel/src/task/process_context.rs");
    assert_eq!(validate_restore_source(&source), Ok(()));
}

#[test]
fn restore_validator_rejects_missing_kernel_selector_guard() {
    let synthetic = r#"
        fn restore_userspace_context(
            thread: &Thread,
            interrupt_frame: &mut InterruptStackFrame,
            saved_regs: &mut SavedRegisters,
        ) -> Result<(), RestoreError> {
            let rip = match VirtAddr::try_new(thread.context.rip) {
                Ok(addr) => addr,
                Err(_) => return Err(RestoreError::NonCanonicalRip),
            };
            let rsp = match VirtAddr::try_new(thread.context.rsp) {
                Ok(addr) => addr,
                Err(_) => return Err(RestoreError::NonCanonicalRsp),
            };
            saved_regs.rax = thread.context.rax;
            interrupt_frame.as_mut().update(|frame| {
                frame.instruction_pointer = rip;
                frame.stack_pointer = rsp;
            });
            Ok(())
        }
    "#;
    assert!(validate_restore_source(synthetic).is_err());
}

#[test]
fn saved_frame_routing_matches_userspace_restore_enforcement() {
    let routing_source = repo_text("kernel/src/interrupts/context_switch.rs");
    let enforcement_source = repo_text("kernel/src/task/process_context.rs");
    assert_eq!(
        validate_routing_matches_enforcement(&routing_source, &enforcement_source),
        Ok(())
    );
}

#[test]
fn routing_enforcement_validator_rejects_has_started_conjunct() {
    let routing_mutant = r#"
        fn saved_context_is_kernel_frame(thread: &Thread) -> bool {
            thread.has_started && is_kernel_code_selector(thread.context.cs)
        }
    "#;
    let enforcement_source = repo_text("kernel/src/task/process_context.rs");
    assert!(validate_routing_matches_enforcement(routing_mutant, &enforcement_source).is_err());
}

#[test]
fn routing_enforcement_validator_rejects_missing_selector_check() {
    let routing_mutant = r#"
        fn saved_context_is_kernel_frame(thread: &Thread) -> bool {
            thread.privilege == ThreadPrivilege::User
        }
    "#;
    let enforcement_source = repo_text("kernel/src/task/process_context.rs");
    assert!(validate_routing_matches_enforcement(routing_mutant, &enforcement_source).is_err());
}

#[test]
fn dispatch_takes_no_process_manager_but_to_fill_a_root_or_deliver() {
    let source = repo_text("kernel/src/interrupts/context_switch.rs");
    assert_eq!(validate_dispatch_takes_no_process_manager(&source), Ok(()));
}

#[test]
fn dispatch_no_pm_validator_rejects_a_poll_before_scheduling() {
    let source = repo_text("kernel/src/interrupts/context_switch.rs");
    let mutant = mutate_function(
        &source,
        "check_need_resched_and_switch",
        "    // Perform scheduling decision\n",
        "    let _guard = crate::process::poll_manager();\n    // Perform scheduling decision\n",
    );
    assert!(validate_dispatch_takes_no_process_manager(&mutant).is_err());
}

#[test]
fn dispatch_no_pm_validator_rejects_a_poll_before_the_cache() {
    let source = repo_text("kernel/src/interrupts/context_switch.rs");
    let mutant = mutate_function(
        &source,
        "dispatch_root",
        "    if cached != 0 {",
        "    let _early = crate::process::poll_manager();\n    if cached != 0 {",
    );
    assert!(validate_dispatch_takes_no_process_manager(&mutant).is_err());
}

#[test]
fn dispatch_no_pm_validator_rejects_a_busy_lock_without_rollback() {
    let source = repo_text("kernel/src/interrupts/context_switch.rs");
    let mutant = mutate_function(
        &source,
        "refuse_user_dispatch",
        "scheduler::abort_dispatch_and_resume(thread_id, resume_thread_id);\n            trace_dispatch_abandon(DispatchAbandonSite::RollbackRootLock);",
        "trace_dispatch_abandon(DispatchAbandonSite::RollbackRootLock);",
    );
    assert!(validate_dispatch_takes_no_process_manager(&mutant).is_err());
}

#[test]
fn dispatch_no_pm_validator_rejects_ungated_delivery() {
    let source = repo_text("kernel/src/interrupts/context_switch.rs");
    let mutant = mutate_function(
        &source,
        "restore_userspace_thread_context",
        "if return_work {",
        "if return_work || true {",
    );
    assert!(validate_dispatch_takes_no_process_manager(&mutant).is_err());
    let mutant = mutate_function(
        &source,
        "check_need_resched_and_switch",
        "\n        && crate::per_cpu::current_thread().is_some_and(|thread| thread.signals.mirror.stop_possible())",
        "",
    );
    assert!(validate_dispatch_takes_no_process_manager(&mutant).is_err());
}

#[test]
fn timer_delivery_takes_no_process_manager() {
    let source = repo_text("kernel/src/signal/delivery.rs");
    let context_switch = repo_text("kernel/src/signal/user_work.rs");
    assert_eq!(validate_timer_delivery_takes_no_process_manager(&source, &context_switch), Ok(()));
}

#[test]
fn timer_delivery_validator_rejects_a_manager_acquisition() {
    let source = repo_text("kernel/src/signal/delivery.rs");
    let context_switch = repo_text("kernel/src/signal/user_work.rs");
    let mutant = mutate_function(
        &source,
        "deliver_current_lockless",
        "    let root = thread.cached_ttbr0;\n",
        "    let _guard = crate::process::try_manager();\n    let root = thread.cached_ttbr0;\n",
    );
    assert!(validate_timer_delivery_takes_no_process_manager(&mutant, &context_switch).is_err());
    let mutant = mutate_function(
        &source,
        "deliver_timer_signal_on_syscall_return",
        "if !deliver_current_lockless(thread_id, &mut user_return, &mut regs, false) {",
        "if crate::process::manager().is_some() {",
    );
    assert!(validate_timer_delivery_takes_no_process_manager(&mutant, &context_switch).is_err());
    // The syscall return claims no POSIX timer, which would try the timer
    // table's lock.
    let mutant = mutate_function(
        &source,
        "deliver_timer_signal_on_syscall_return",
        "if !deliver_current_lockless(thread_id, &mut user_return, &mut regs, false) {",
        "if !deliver_current_lockless(thread_id, &mut user_return, &mut regs, true) {",
    );
    assert!(validate_timer_delivery_takes_no_process_manager(&mutant, &context_switch).is_err());
}

#[test]
fn timer_delivery_validator_rejects_disabled_delivery() {
    let source = repo_text("kernel/src/signal/delivery.rs");
    let context_switch = repo_text("kernel/src/signal/user_work.rs");
    let leaf = function_body(&source, "deliver_timer_signal_lockless").unwrap();
    let open = leaf.find('{').unwrap();
    let start = leaf.as_ptr() as usize - source.as_ptr() as usize;
    let disabled = format!(
        "{}{{\n    false\n}}{}",
        &source[..start + open],
        &source[start + leaf.len()..]
    );
    assert!(validate_timer_delivery_takes_no_process_manager(&disabled, &context_switch).is_err());
    let mutant = mutate_function(
        &source,
        "deliver_timer_signal_lockless",
        "    let mirror = &signals.mirror;\n",
        "    return false;\n    let mirror = &signals.mirror;\n",
    );
    assert!(validate_timer_delivery_takes_no_process_manager(&mutant, &context_switch).is_err());
    let mutant = mutate_function(
        &source,
        "deliver_timer_signal_lockless",
        "    claim.commit();\n",
        "",
    );
    assert!(validate_timer_delivery_takes_no_process_manager(&mutant, &context_switch).is_err());
    let mutant = mutate_function(
        &context_switch,
        "deliver_x86",
        "    if delivery::deliver_current_timer_signal_lockless(thread_id, &mut user_return, &mut user.regs) {\n        apply_x86(user, &user_return);\n        return false;\n    }\n",
        "",
    );
    assert!(validate_timer_delivery_takes_no_process_manager(&source, &mutant).is_err());
}

#[test]
fn signal_mirror_reader_is_bounded() {
    let source = repo_text("kernel/src/signal/types.rs");
    assert_eq!(validate_signal_mirror_reader_is_bounded(&source), Ok(()));
}

#[test]
fn signal_mirror_validator_rejects_a_reader_that_waits_for_the_writer() {
    let source = repo_text("kernel/src/signal/types.rs");
    let mutant = mutate_function(
        &source,
        "try_read",
        "for _ in 0..READ_ATTEMPTS {",
        "loop {",
    );
    assert!(validate_signal_mirror_reader_is_bounded(&mutant).is_err());
    let mutant = mutate_function(
        &source,
        "try_read",
        "for _ in 0..READ_ATTEMPTS {",
        "for _ in 0.. {",
    );
    assert!(validate_signal_mirror_reader_is_bounded(&mutant).is_err());
}

#[test]
fn syscall_return_delivers_timer_signal_before_the_manager() {
    let source = repo_text("kernel/src/syscall/handler.rs");
    assert_eq!(validate_syscall_return_delivers_timer_signal_first(&source), Ok(()));
}

#[test]
fn syscall_return_validator_rejects_the_manager_first() {
    let source = repo_text("kernel/src/syscall/handler.rs");
    let mutant = mutate_function(
        &source,
        "deliver_signals_on_syscall_return",
        "    if crate::signal::delivery::deliver_timer_signal_on_syscall_return(current_thread_id, frame) {\n        return false;\n    }\n",
        "",
    );
    assert!(validate_syscall_return_delivers_timer_signal_first(&mutant).is_err());
}

#[test]
fn first_run_dispatch_logs_only_after_installation() {
    let source = repo_text("kernel/src/interrupts/context_switch.rs");
    assert_eq!(validate_first_run_dispatch_has_no_logging(&source), Ok(()));
}

#[test]
fn first_run_logging_validator_rejects_aborted_arm_logging() {
    let synthetic = r#"
        fn restore_userspace_thread_context() {
            if !has_started {
                match setup_first_userspace_entry() {
                    FirstUserspaceEntry::Installed => {
                        log::info!("First run installed");
                        thread.has_started = true;
                    }
                    FirstUserspaceEntry::Aborted(reason) => {
                        log::info!("First run aborted: {}", reason);
                        scheduler::abort_dispatch_and_resume(thread_id, resume_thread_id);
                        scheduler::set_resched_wanted();
                    }
                }
            }
        }

        fn setup_first_userspace_entry() {
            interrupt_frame.as_mut().update(|frame| {
                frame.code_segment = crate::gdt::user_code_selector();
                log::info!("ring 3 committed");
            });
        }
    "#;
    assert!(validate_first_run_dispatch_has_no_logging(synthetic).is_err());
}

#[test]
fn first_run_logging_validator_rejects_setup_prologue_logging() {
    let synthetic = r#"
        fn restore_userspace_thread_context() {
            if !has_started {
                match setup_first_userspace_entry() {
                    FirstUserspaceEntry::Installed => {
                        log::info!("First run installed");
                        thread.has_started = true;
                    }
                    FirstUserspaceEntry::Aborted(reason) => {
                        raw_serial_str(reason);
                        scheduler::abort_dispatch_and_resume(thread_id, resume_thread_id);
                        scheduler::set_resched_wanted();
                    }
                }
            }
        }

        fn setup_first_userspace_entry() {
            log::info!("attempting first entry");
            interrupt_frame.as_mut().update(|frame| {
                frame.code_segment = crate::gdt::user_code_selector();
                log::info!("ring 3 committed");
            });
        }
    "#;
    assert!(validate_first_run_dispatch_has_no_logging(synthetic).is_err());
}

#[test]
fn first_userspace_entry_installs_address_space_before_ring3_commit() {
    let source = repo_text("kernel/src/interrupts/context_switch.rs");
    assert_eq!(validate_first_userspace_entry_source(&source), Ok(()));
}

#[test]
fn first_userspace_entry_validator_rejects_write_first_dispatch() {
    let synthetic = r#"
        fn restore_userspace_thread_context(
            thread_id: u64,
            interrupt_frame: &mut InterruptStackFrame,
            saved_regs: &mut SavedRegisters,
        ) {
            thread.has_started = true;
            setup_first_userspace_entry(thread_id, interrupt_frame, saved_regs);
        }

        fn setup_first_userspace_entry(
            interrupt_frame: &mut InterruptStackFrame,
            saved_regs: &mut SavedRegisters,
        ) {
            interrupt_frame.as_mut().update(|frame| {
                frame.code_segment = crate::gdt::user_code_selector();
            });
            saved_regs.rax = 0;
            if let Some(cr3_value) = process.cr3_value() {
                crate::per_cpu::set_next_cr3(cr3_value);
                crate::gdt::set_kernel_stack(kernel_stack_top);
            }
        }
    "#;
    assert!(validate_first_userspace_entry_source(synthetic).is_err());
}

#[test]
fn first_userspace_entry_validator_rejects_idle_abort_recovery() {
    let synthetic = r#"
        fn restore_userspace_thread_context(
            thread_id: u64,
            resume_thread_id: u64,
            interrupt_frame: &mut InterruptStackFrame,
            saved_regs: &mut SavedRegisters,
        ) {
            match setup_first_userspace_entry(thread_id, interrupt_frame, saved_regs) {
                FirstUserspaceEntry::Installed => {
                    scheduler::with_thread_mut(thread_id, |thread| {
                        thread.has_started = true;
                    });
                }
                FirstUserspaceEntry::Aborted(_) => {
                    scheduler::abort_dispatch_and_resume(thread_id, resume_thread_id);
                    setup_idle_return(interrupt_frame);
                    scheduler::set_resched_wanted();
                }
            }
        }

        fn setup_first_userspace_entry(
            interrupt_frame: &mut InterruptStackFrame,
            saved_regs: &mut SavedRegisters,
        ) {
            if let Some(cr3_value) = process.cr3_value() {
                crate::per_cpu::set_next_cr3(cr3_value);
            } else {
                return FirstUserspaceEntry::Aborted("missing CR3");
            }
            if let Some(kernel_stack_top) = thread.kernel_stack_top {
                crate::gdt::set_kernel_stack(kernel_stack_top);
            } else {
                return FirstUserspaceEntry::Aborted("missing RSP0");
            }
            interrupt_frame.as_mut().update(|frame| {
                frame.code_segment = crate::gdt::user_code_selector();
            });
            saved_regs.rax = 0;
            FirstUserspaceEntry::Installed
        }
    "#;
    assert!(validate_first_userspace_entry_source(synthetic).is_err());
}

#[test]
fn blocked_syscall_dispatch_resolves_cr3_before_commit() {
    let source = repo_text("kernel/src/interrupts/context_switch.rs");
    assert_eq!(
        validate_blocked_syscall_dispatch_resolves_cr3(&source),
        Ok(())
    );
}

#[test]
fn blocked_syscall_dispatch_validator_rejects_per_use_cr3_guards() {
    let source = repo_text("kernel/src/interrupts/context_switch.rs");
    let mutant = mutate_function(
        &source,
        "resume_kernel_context",
        "crate::per_cpu::set_next_cr3(root);",
        "if let Some(cr3_val) = process.cr3_value() { crate::per_cpu::set_next_cr3(cr3_val); }",
    );
    assert!(validate_blocked_syscall_dispatch_resolves_cr3(&mutant).is_err());
}

#[test]
fn blocked_syscall_dispatch_validator_rejects_log_only_no_cr3() {
    let source = repo_text("kernel/src/interrupts/context_switch.rs");
    let mutant = mutate_function(
        &source,
        "dispatch_root",
        "        if let Some(ref mut thread) = process.main_thread {\n            thread.set_terminated();\n        }\n",
        "",
    );
    assert!(validate_blocked_syscall_dispatch_resolves_cr3(&mutant).is_err());
    let mutant = mutate_function(
        &source,
        "refuse_user_dispatch",
        "            scheduler::with_thread_mut(thread_id, |thread| thread.set_terminated());\n",
        "",
    );
    assert!(validate_blocked_syscall_dispatch_resolves_cr3(&mutant).is_err());
}

#[test]
fn blocked_syscall_dispatch_validator_rejects_late_no_cr3_refusal() {
    let source = repo_text("kernel/src/interrupts/context_switch.rs");
    let mutant = mutate_function(
        &source,
        "resume_kernel_context",
        "    // Restore interrupt frame with KERNEL context\n",
        "    let _late = dispatch_root(thread_id, 0);\n    // Restore interrupt frame with KERNEL context\n",
    );
    assert!(validate_blocked_syscall_dispatch_resolves_cr3(&mutant).is_err());
    let mutant = mutate_function(
        &source,
        "resume_kernel_context",
        "            refuse_user_dispatch(thread_id, resume_thread_id, refusal, true, interrupt_frame);\n            return;\n",
        "            refuse_user_dispatch(thread_id, resume_thread_id, refusal, true, interrupt_frame);\n            0\n",
    );
    assert!(validate_blocked_syscall_dispatch_resolves_cr3(&mutant).is_err());
    let mutant = mutate_function(
        &source,
        "dispatch_root",
        "    if refuse_unpublished_dispatch(process, thread_id, pid.as_u64()) {\n        return Err(RootRefusal::Unpublished);\n    }\n    let Some(root) = process.cr3_value() else {",
        "    let Some(root) = process.cr3_value() else {",
    );
    assert!(validate_blocked_syscall_dispatch_resolves_cr3(&mutant).is_err());
}

/// #3345: preparing a descriptor-table copy is the fallible step and takes no
/// descriptor references; only publishing a prepared entry adds one. Clone may
/// therefore prepare before its allocations and still acquire references only
/// at publication.
fn validate_prepared_fd_copy_takes_no_references(fd: &str) -> Result<(), String> {
    let bodies = module_function_bodies(fd);
    for name in ["prepare_copy", "prepare_copy_where", "prepare_path"] {
        let found = bodies.get(name).map(Vec::as_slice).unwrap_or(&[]);
        if found.is_empty() {
            return Err(format!("fd.rs has no {name}"));
        }
        for body in found {
            let mask = code_mask(body);
            for taking in ["add_reference", "snapshot", "publish", "share", "copy_with_path"] {
                if !call_offsets(body, &mask, taking).is_empty() {
                    return Err(format!("fd.rs {name} takes descriptor references ({taking})"));
                }
            }
        }
    }
    let publishes = bodies.get("publish").map(Vec::as_slice).unwrap_or(&[]);
    let entry_publish = publishes
        .iter()
        .find(|body| compact_code(body).starts_with("{letentry=self.snapshot();"))
        .ok_or("fd.rs has no PreparedDescriptor::publish")?;
    if call_offsets(entry_publish, &code_mask(entry_publish), "add_reference").len() != 1 {
        return Err("PreparedDescriptor::publish must add exactly one descriptor reference".to_string());
    }
    Ok(())
}

fn validate_clone_publication_lifecycle(clone: &str) -> Result<(), String> {
    let sources = rust_sources_below("kernel/src");
    let mut ready_writes = Vec::new();
    for (path, source) in sources {
        let mask = code_mask(source);
        for (offset, _) in source.match_indices("ProcessState::Ready") {
            if !mask.get(offset).copied().unwrap_or(false) {
                continue;
            }
            let line_start = source[..offset]
                .rfind('\n')
                .map(|line| line + 1)
                .unwrap_or(0);
            let prefix = source[line_start..offset].trim_end();
            let Some(operator) = prefix.as_bytes().last().copied() else {
                continue;
            };
            if operator != b'=' {
                continue;
            }
            let before_operator = prefix
                .as_bytes()
                .get(prefix.len().saturating_sub(2))
                .copied();
            if before_operator.is_some_and(|byte| matches!(byte, b'=' | b'!' | b'<' | b'>')) {
                continue;
            }
            ready_writes.push(path.clone());
        }
    }
    if ready_writes.is_empty()
        || ready_writes
            .iter()
            .any(|path| !path.ends_with("kernel/src/process/process.rs"))
    {
        return Err("ProcessState::Ready writes escaped the lifecycle module".to_string());
    }

    let process = repo_text("kernel/src/process/process.rs");
    let admits = function_body(&process, "admits_clone")
        .ok_or_else(|| "missing Process::admits_clone".to_string())?;
    let unpublished = function_body(&process, "is_unpublished")
        .ok_or_else(|| "missing Process::is_unpublished".to_string())?;
    let admits = normalized_code(admits).replace(' ', "");
    let unpublished = normalized_code(unpublished).replace(' ', "");
    if admits.contains("_=>")
        || !admits.contains("matchself.state{")
        || !admits.contains("ProcessState::Creating=>false")
        || !admits.contains("ProcessState::Ready|ProcessState::Running|ProcessState::Blocked=>true")
        || !admits.contains("ProcessState::Terminated(_)=>false")
        || admits.contains("ProcessState::Creating=>true")
        || admits.contains("ProcessState::Terminated(_)=>true")
    {
        return Err("admits_clone is not an exhaustive live-row predicate".to_string());
    }
    if unpublished.contains("_=>")
        || !unpublished.contains("matchself.state{")
        || !unpublished.contains("ProcessState::Creating=>true")
        || !unpublished.contains("ProcessState::Ready=>false")
        || !unpublished.contains("ProcessState::Running=>false")
        || !unpublished.contains("ProcessState::Blocked=>false")
        || !unpublished.contains("ProcessState::Terminated(_)=>false")
        || unpublished.matches("=>true").count() != 1
    {
        return Err("is_unpublished does not accept exactly Creating".to_string());
    }

    let clone_body =
        function_body(clone, "sys_clone_thread").ok_or_else(|| "missing sys_clone_thread body".to_string())?;
    let clone_mask = code_mask(clone_body);

    let admission_calls = call_offsets(clone_body, &clone_mask, "admit_clone_into");
    if admission_calls.len() != 1 {
        return Err(format!(
            "sys_clone must call admit_clone_into exactly once, found {}",
            admission_calls.len()
        ));
    }
    let admission = admission_calls[0];

    let insert_calls = call_offsets(clone_body, &clone_mask, "insert_process");
    if insert_calls.len() != 1 {
        return Err(format!(
            "sys_clone must call insert_process exactly once, found {}",
            insert_calls.len()
        ));
    }
    let insert = insert_calls[0];

    // CLONE_FS shares the CWD cell; without it clone snapshots an independent cell.
    let cwd_copies = call_offsets(clone_body, &clone_mask, "try_copy")
        .into_iter().filter(|offset| clone_body[..*offset].trim_end().ends_with("cwd.")).collect::<Vec<_>>();
    let cwd_shares = call_offsets(clone_body, &clone_mask, "share")
        .into_iter().filter(|offset| clone_body[..*offset].trim_end().ends_with("cwd.")).collect::<Vec<_>>();
    // #3345: a private descriptor table is prepared from the parent's (fallible,
    // no references taken) and published later; CLONE_FILES shares the table.
    // A direct `parent_fds.clone()` would take references outside that shape.
    let parent_fds_calls = |name: &str| {
        call_offsets(clone_body, &clone_mask, name)
            .into_iter().filter(|offset| clone_body[..*offset].trim_end().ends_with("parent_fds."))
            .collect::<Vec<_>>()
    };
    let fd_prepares = parent_fds_calls("prepare_copy");
    let fd_shares = parent_fds_calls("share");
    let fd_table_clones = parent_fds_calls("clone");
    let fd_publishes = call_offsets(clone_body, &clone_mask, "publish")
        .into_iter().filter(|offset| clone_body[..*offset].trim_end().ends_with("table."))
        .collect::<Vec<_>>();
    if cwd_copies.len() != 1
        || cwd_shares.len() != 1
        || fd_prepares.len() != 1
        || fd_publishes.len() != 1
        || fd_shares.len() != 1
        || !fd_table_clones.is_empty()
    {
        return Err(format!(
            "sys_clone must share/copy cwd and prepare/publish or share fd_table exactly once, found cwd-copy={} cwd-share={} fd-prepare={} fd-publish={} fd-share={} fd-clone={}",
            cwd_copies.len(), cwd_shares.len(),
            fd_prepares.len(), fd_publishes.len(), fd_shares.len(), fd_table_clones.len()
        ));
    }
    // #3375 (E2.8) dropped `parent_cr3` from the tuple: the clone shares the
    // parent's address space object, so `parent_tg_id` now opens the binding.
    let parent_state_binding = identifier_offsets(clone_body, &clone_mask, "parent_tg_id")
        .first()
        .copied()
        .ok_or_else(|| "sys_clone has no parent-state copy block".to_string())?;
    let parent_state_block = braced_block(clone_body, &clone_mask, parent_state_binding)
        .ok_or_else(|| "sys_clone parent-state copy block is not brace balanced".to_string())?;
    let parent_state_end = parent_state_binding + parent_state_block.len();
    if ![cwd_copies[0], cwd_shares[0]].iter()
        .all(|offset| (parent_state_binding..parent_state_end).contains(offset))
        || !compact_code(parent_state_block).contains(
            "ifflags&CLONE_FS!=0{process.cwd.share()}else{matchprocess.cwd.try_copy(){Ok(cwd)=>cwd,Err(_)=>returnSyscallResult::Err(super::errno::ENOMEMasu64),}}"
        )
    {
        return Err("sys_clone cwd read escaped the parent-state copy block".to_string());
    }
    // #813: acquiring descriptor references is delayed until fallible setup is
    // finished. It remains in the SAME admission-to-publication PM transaction,
    // checked below, and derives the table from the admitted parent. Since
    // #3345 the fallible part (`prepare_copy`, which takes no references, see
    // `validate_prepared_fd_copy_takes_no_references`) may come earlier; the
    // references are taken by the one statement that publishes the prepared
    // copy or shares the table.
    let fd_start = clone_body.find("let parent_fds =")
        .ok_or("sys_clone has no admitted parent descriptor snapshot")?;
    let branch_start = clone_body[fd_start..].find("if flags & CLONE_FILES != 0 {")
        .map(|offset| fd_start + offset).ok_or("missing CLONE_FILES branch")?;
    let share_arm = braced_block(clone_body, &clone_mask, branch_start)
        .ok_or("unbalanced CLONE_FILES branch")?;
    let copy_start = branch_start + share_arm.len();
    let copy_arm = braced_block(clone_body, &clone_mask, copy_start)
        .ok_or("missing independent descriptor copy branch")?;
    let fd_end = copy_start + copy_arm.len();
    let fd_prepare_arm = &clone_body[fd_start..fd_end];
    let fd_prepare = compact_code(fd_prepare_arm);
    let fd_acquire = clone_body.find("child_process.fd_table = match private_fds {")
        .ok_or("sys_clone must share/copy the admitted parent's fd table according to CLONE_FILES")?;
    let fd_acquire_block = braced_block(clone_body, &clone_mask, fd_acquire)
        .ok_or("unbalanced descriptor publication")?;
    let fd_acquire_end = fd_acquire + fd_acquire_block.len();
    if !fd_prepare.contains("letparent_fds=&manager.get_process(parent_pid).expect(")
        || !fd_prepare.contains(".fd_table;")
        || !fd_prepare.contains(
            "letprivate_fds=ifflags&CLONE_FILES!=0{None}else{matchparent_fds.prepare_copy(vfork.is_some()){Ok(copy)=>Some(copy),Err(error)=>returnSyscallResult::Err(errorasu64),}"
        )
        || !(fd_start..fd_end).contains(&fd_prepares[0])
        || compact_code(fd_acquire_block)
            != "child_process.fd_table=matchprivate_fds{Some(table)=>table.publish(),None=>parent_fds.share(),}"
        || !(fd_acquire..fd_acquire_end).contains(&fd_publishes[0])
        || !(fd_acquire..fd_acquire_end).contains(&fd_shares[0])
        || !(admission < fd_start && fd_end <= fd_acquire)
    {
        return Err("sys_clone must share/copy the admitted parent's fd table according to CLONE_FILES".to_string());
    }
    validate_prepared_fd_copy_takes_no_references(&repo_text("kernel/src/ipc/fd.rs"))?;
    let fd_clone = fd_acquire;
    let stack_allocations = call_offsets(clone_body, &clone_mask, "alloc_kernel_stack");
    if stack_allocations.len() != 1
        || !(admission < stack_allocations[0]
            && stack_allocations[0] < fd_clone
            && fd_clone < insert)
    {
        return Err(
            "sys_clone fd references must be acquired after allocation and before publication"
                .to_string(),
        );
    }
    let after_fd_copy = &clone_body[fd_clone..insert];
    let after_fd_mask = code_mask(after_fd_copy);
    if !identifier_offsets(after_fd_copy, &after_fd_mask, "return").is_empty()
        || after_fd_copy
            .as_bytes()
            .iter()
            .enumerate()
            .any(|(i, byte)| after_fd_mask[i] && *byte == b'?')
    {
        return Err(
            "sys_clone has a fallible exit after copying descriptor references".to_string(),
        );
    }
    if admission >= insert || admission >= parent_state_binding {
        return Err(
            "sys_clone admits the clone after deriving parent state or publishing the child"
                .to_string(),
        );
    }

    let admission_arm = identifier_offsets(clone_body, &clone_mask, "if")
        .into_iter()
        .find_map(|if_offset| {
            let block = braced_block(clone_body, &clone_mask, if_offset)?;
            let open = block.find('{')?;
            (!call_offsets(
                &block[..open],
                &code_mask(&block[..open]),
                "admit_clone_into",
            )
            .is_empty())
            .then_some(block)
        })
        .ok_or_else(|| {
            "sys_clone admission call is not the condition of a refusal arm".to_string()
        })?;
    let admission_arm_mask = code_mask(admission_arm);
    let compact_admission_arm = normalized_code(admission_arm).replace(' ', "");
    if identifier_offsets(admission_arm, &admission_arm_mask, "return").len() != 1
        || identifier_offsets(admission_arm, &admission_arm_mask, "Err").len() != 1
        || identifier_offsets(admission_arm, &admission_arm_mask, "EAGAIN").len() != 1
        || !compact_admission_arm.contains("returnSyscallResult::Err(super::errno::EAGAINasu64);")
    {
        return Err("sys_clone admission refusal must return super::errno::EAGAIN".to_string());
    }

    let manager_guard_bindings = binding_offsets(clone_body, &clone_mask, "manager_guard");
    if manager_guard_bindings.len() != 1 {
        return Err(format!(
            "sys_clone must bind manager_guard exactly once, found {}",
            manager_guard_bindings.len()
        ));
    }
    let manager_guard_statement_end = (manager_guard_bindings[0]..clone_body.len())
        .find(|offset| clone_mask[*offset] && clone_body.as_bytes()[*offset] == b';')
        .ok_or_else(|| "sys_clone manager_guard binding has no terminator".to_string())?;
    if !normalized_code(&clone_body[manager_guard_bindings[0]..=manager_guard_statement_end])
        .contains("crate::process::manager()")
    {
        return Err("sys_clone manager_guard is not bound from the process manager".to_string());
    }
    if manager_guard_bindings[0] >= admission {
        return Err("sys_clone manager_guard is bound after clone admission".to_string());
    }

    let manager_guard_drops = call_offsets(clone_body, &clone_mask, "drop")
        .into_iter()
        .filter(|offset| {
            let statement_end = (*offset..clone_body.len())
                .find(|index| clone_mask[*index] && clone_body.as_bytes()[*index] == b';')
                .unwrap_or(clone_body.len());
            normalized_code(&clone_body[*offset..statement_end]).replace(' ', "")
                == "drop(manager_guard)"
        })
        .collect::<Vec<_>>();
    let (init_refusal_start, init_refusal_arm) = identifier_offsets(clone_body, &clone_mask, "if")
        .into_iter()
        .find_map(|if_offset| {
            let block = braced_block(clone_body, &clone_mask, if_offset)?;
            let open = block.find('{')?;
            (call_offsets(
                &block[..open],
                &code_mask(&block[..open]),
                "refuses_init_group_clone",
            )
            .len()
                == 1)
                .then_some((if_offset, block))
        })
        .ok_or_else(|| "sys_clone init-group refusal is not an if guard".to_string())?;
    let init_refusal_range = init_refusal_start..init_refusal_start + init_refusal_arm.len();
    let init_refusal_mask = code_mask(init_refusal_arm);
    let compact_init_refusal = normalized_code(init_refusal_arm).replace(' ', "");
    if manager_guard_drops
        .iter()
        .filter(|drop| init_refusal_range.contains(drop))
        .count()
        != 1
        || identifier_offsets(init_refusal_arm, &init_refusal_mask, "return").len() != 1
        || !compact_init_refusal
            .contains("returnSyscallResult::Err(super::errno::EINVALasu64);")
    {
        return Err(
            "sys_clone init-group refusal must drop the guard and return EINVAL".to_string(),
        );
    }
    if manager_guard_drops.iter().any(|drop| {
        admission < *drop && *drop < insert && !init_refusal_range.contains(drop)
    }) {
        return Err(
            "sys_clone drops manager_guard between clone admission and child publication"
                .to_string(),
        );
    }

    let child_thread_bindings = binding_offsets(clone_body, &clone_mask, "child_thread");
    if child_thread_bindings.len() != 1 {
        return Err(format!(
            "sys_clone must construct child_thread exactly once, found {} bindings",
            child_thread_bindings.len()
        ));
    }
    let child_thread_literal = braced_block(clone_body, &clone_mask, child_thread_bindings[0])
        .ok_or_else(|| "sys_clone child_thread binding has no Thread literal".to_string())?;
    let child_thread_literal_mask = code_mask(child_thread_literal);
    if code_offsets(
        child_thread_literal,
        &child_thread_literal_mask,
        "crate::task::thread::ThreadState::Blocked",
    )
    .len()
        != 1
        || !normalized_code(child_thread_literal)
            .replace(' ', "")
            .contains("state:crate::task::thread::ThreadState::Blocked,")
    {
        return Err("sys_clone child Thread must be constructed Blocked".to_string());
    }

    let attach_calls = call_offsets(clone_body, &clone_mask, "attach_main_thread_unpublished");
    if attach_calls.len() != 1 {
        return Err(format!(
            "sys_clone must call attach_main_thread_unpublished exactly once, found {}",
            attach_calls.len()
        ));
    }
    let set_main_thread_calls = call_offsets(clone_body, &clone_mask, "set_main_thread");
    if !set_main_thread_calls.is_empty() {
        return Err(format!(
            "sys_clone must not call set_main_thread, found {} calls",
            set_main_thread_calls.len()
        ));
    }
    if !assigned_value_offsets(clone_body, &clone_mask, "ProcessState::Ready").is_empty() {
        return Err(
            "sys_clone writes ProcessState::Ready outside the lifecycle module".to_string(),
        );
    }

    let set_ready_calls = call_offsets(clone_body, &clone_mask, "set_ready");
    // #3371 (E1-13) copies the scheduler's thread before the row insert and
    // marks that copy Ready (ae8f286b2). The copy is reachable by no CPU until
    // `spawn_admitted` hands it over after the guard drop, so its Ready write is
    // no publication; it is pinned separately below. The row's own thread
    // write stays the publication step.
    let (scheduler_copy_ready, runnable_thread_writes): (Vec<usize>, Vec<usize>) =
        assigned_value_offsets(
            clone_body,
            &clone_mask,
            "crate::task::thread::ThreadState::Ready",
        )
        .into_iter()
        .partition(|offset| compact_code(&clone_body[..*offset]).ends_with("scheduler_thread.state="));
    let publication_manager_guard_drops = manager_guard_drops
        .into_iter()
        .filter(|drop| !init_refusal_range.contains(drop))
        .collect::<Vec<_>>();
    let spawn_calls = call_offsets(clone_body, &clone_mask, "spawn_admitted");
    let scheduler_thread_uses = identifier_offsets(clone_body, &clone_mask, "scheduler_thread");
    let scheduler_copy_bindings = binding_offsets(clone_body, &clone_mask, "scheduler_thread");
    if scheduler_copy_ready.len() != 1
        || scheduler_copy_bindings.len() != 1
        || spawn_calls.len() != 1
        || scheduler_thread_uses.len() != 3
        || !compact_code(&clone_body[spawn_calls[0]..])
            .starts_with("spawn_admitted(scheduler_thread,admission);")
        || !(scheduler_copy_bindings[0] < scheduler_copy_ready[0]
            && scheduler_copy_ready[0] < spawn_calls[0])
    {
        return Err(
            "sys_clone scheduler copy must be bound once, made Ready once and handed only to spawn_admitted"
                .to_string(),
        );
    }
    let publication_steps = [
        ("attach_main_thread_unpublished", attach_calls.as_slice()),
        ("insert_process", insert_calls.as_slice()),
        ("set_ready", set_ready_calls.as_slice()),
        ("ThreadState::Ready", runnable_thread_writes.as_slice()),
        (
            "drop(manager_guard)",
            publication_manager_guard_drops.as_slice(),
        ),
        ("spawn_admitted", spawn_calls.as_slice()),
    ];
    let mut publication_sequence = Vec::new();
    for (name, offsets) in publication_steps {
        if offsets.len() != 1 {
            return Err(format!(
                "sys_clone publication step {name} must appear exactly once, found {}",
                offsets.len()
            ));
        }
        publication_sequence.push((name, offsets[0]));
    }
    if let Some(link) = publication_sequence
        .windows(2)
        .find(|link| link[0].1 >= link[1].1)
    {
        return Err(format!(
            "sys_clone publication sequence link broke: {} must precede {}",
            link[0].0, link[1].0
        ));
    }

    let manager = repo_text("kernel/src/process/manager.rs");
    validate_exec_group_guard_census(&manager)?;
    Ok(())
}

/// Splits out from `validate_clone_publication_lifecycle` so a mutation test
/// can drive it directly against a doctored `manager.rs` string instead of
/// disk content (`validate_clone_publication_lifecycle` always re-reads the
/// real file internally, which would make in-memory mutation invisible to it).
///
/// Ruling S2 (#1781, #1718): an exec does not retire an address space another
/// thread runs on. Each of the four `exec_process` /
/// `exec_process_with_argv` bodies refuses to commit while another thread of
/// its process runs (`exec_blocked_by_group`, an `if` guard returning `Err`)
/// and leaves the old address space to the rows that share it without sharing
/// the thread group (`AddressSpace::leave_row`, E2.8), both before it retires
/// the old root (`retire_tables`, only for the last row). The argv bodies guard before they consume the prepared image, so an
/// exec that has to wait keeps it. This is a per-arch census only in that it
/// labels which arch failed; the requirement itself is arch-uniform.
fn validate_exec_group_guard_census(manager: &str) -> Result<(), String> {
    let manager_bodies = module_function_bodies(manager);
    let guard_definitions = manager_bodies
        .get("exec_blocked_by_group")
        .map_or(0, Vec::len);
    if guard_definitions != 1 {
        return Err(format!(
            "exec_blocked_by_group must be defined exactly once, found {guard_definitions}"
        ));
    }

    let mut exec_bodies = Vec::new();
    for name in ["exec_process", "exec_process_with_argv"] {
        for body in manager_bodies.get(name).into_iter().flatten() {
            exec_bodies.push((name, *body));
        }
    }
    let aarch64_exec_count = exec_bodies
        .iter()
        .filter(|(_, body)| body.contains("[ARM64]"))
        .count();
    let x86_exec_count = exec_bodies.len() - aarch64_exec_count;
    if exec_bodies.len() != 4 || aarch64_exec_count != 2 || x86_exec_count != 2 {
        return Err(format!(
            "exec body census must be four total (two aarch64, two x86), found total={} aarch64={} x86={}",
            exec_bodies.len(),
            aarch64_exec_count,
            x86_exec_count
        ));
    }
    for (name, body) in exec_bodies {
        let arch = if body.contains("[ARM64]") {
            "aarch64"
        } else {
            "x86"
        };
        let body_mask = code_mask(body);
        let guard_calls = call_offsets(body, &body_mask, "exec_blocked_by_group");
        if guard_calls.len() != 1 {
            return Err(format!(
                "{arch} {name} must call exec_blocked_by_group exactly once, found {}",
                guard_calls.len()
            ));
        }
        let handoffs = call_offsets(body, &body_mask, "leave_row");
        if handoffs.len() != 1 {
            return Err(format!(
                "{arch} {name} must call leave_row exactly once, found {}",
                handoffs.len()
            ));
        }
        let retire = code_offsets(body, &body_mask, "old.retire_tables()");
        if retire.len() != 1 {
            return Err(format!("{arch} {name} lacks its unique retirement boundary"));
        }
        if guard_calls[0] >= handoffs[0] || handoffs[0] >= retire[0] {
            return Err(format!(
                "{arch} {name} must wait for its group and hand the old address space on before retiring its root"
            ));
        }
        if name == "exec_process_with_argv" {
            let consume = code_offsets(body, &body_mask, "prepared.take()");
            if consume.len() != 1 || guard_calls[0] >= consume[0] {
                return Err(format!(
                    "{arch} {name} must wait for its group before consuming the prepared image"
                ));
            }
        }
        let guard_arm = identifier_offsets(body, &body_mask, "if")
            .into_iter()
            .find_map(|if_offset| {
                let block = braced_block(body, &body_mask, if_offset)?;
                let open = block.find('{')?;
                (call_offsets(
                    &block[..open],
                    &code_mask(&block[..open]),
                    "exec_blocked_by_group",
                )
                .len()
                    == 1)
                    .then_some(block)
            })
            .ok_or_else(|| format!("{arch} {name} group check is not an if guard"))?;
        if !normalized_code(guard_arm).contains("return Err(") {
            return Err(format!("{arch} {name} group guard does not return Err"));
        }
    }
    Ok(())
}

fn validate_aarch64_row_unpublished_dispatch(source: &str) -> Result<(), String> {
    let set_next = function_body(source, "set_next_ttbr0_for_thread")
        .ok_or_else(|| "missing set_next_ttbr0_for_thread".to_string())?;
    let set_next_mask = code_mask(set_next);
    let refusal = identifier_offsets(set_next, &set_next_mask, "refuse_unpublished_dispatch");
    // The root comes from the row's address space (`cr3_value`, E2.8).
    let root = identifier_offsets(set_next, &set_next_mask, "cr3_value");
    if refusal.len() != 1
        || root.is_empty()
        || refusal[0] >= root[0]
        || !set_next.contains("return TtbrResult::RowUnpublished;")
    {
        return Err("aarch64 computes TTBR0 before refusing an unpublished row".to_string());
    }

    let enum_offset = source
        .find("enum TtbrResult")
        .ok_or_else(|| "missing TtbrResult enum".to_string())?;
    let enum_body = braced_block(source, &code_mask(source), enum_offset)
        .ok_or_else(|| "TtbrResult enum is not brace balanced".to_string())?;
    if !enum_body.contains("RowUnpublished") {
        return Err("TtbrResult lacks RowUnpublished".to_string());
    }

    let source_mask = code_mask(source);
    let ttbr_matches: Vec<&str> = identifier_offsets(source, &source_mask, "match")
        .into_iter()
        .filter_map(|offset| braced_block(source, &source_mask, offset))
        .filter(|block| {
            let header = block.split_once('{').map_or(*block, |(header, _)| header);
            header.contains("set_next_ttbr0_for_thread") || header.contains("ttbr_result")
        })
        .collect();
    if ttbr_matches.len() != 3
        || ttbr_matches
            .iter()
            .any(|block| !block.contains("TtbrResult::RowUnpublished"))
    {
        return Err("RowUnpublished is not handled at every TtbrResult match".to_string());
    }
    let refusal_body = function_body(source, "refuse_unpublished_dispatch")
        .ok_or_else(|| "missing aarch64 unpublished-row predicate".to_string())?;
    if !refusal_body.contains("USERSPACE_DISPATCH_CREATING_REFUSED.fetch_add")
        || !source.contains("pub fn userspace_dispatch_creating_refused() -> u64")
        || source
            .matches("#[cfg(feature = \"boot_tests\")]\npub fn userspace_dispatch_creating_refused")
            .count()
            != 1
    {
        return Err("aarch64 unpublished-row counter is not readable".to_string());
    }
    Ok(())
}

fn validate_aarch64_failed_exec_ttbr0_rollback(source: &str) -> Result<(), String> {
    let exec = function_body(source, "sys_exec_aarch64")
        .ok_or_else(|| "missing sys_exec_aarch64".to_string())?;
    let exec_mask = code_mask(exec);
    let capture = call_offsets(exec, &exec_mask, "read_ttbr0_for_exec");
    let switch = call_offsets(exec, &exec_mask, "switch_ttbr0_to_kernel");
    let manager_exec = call_offsets(exec, &exec_mask, "exec_process_with_argv");
    if capture.len() != 1
        || switch.len() != 1
        || manager_exec.len() != 1
        || capture[0] >= switch[0]
        || switch[0] >= manager_exec[0]
    {
        return Err(
            "aarch64 exec must capture TTBR0 immediately before its fallible kernel-root transition"
                .to_string(),
        );
    }

    let err_offset = code_offsets(exec, &exec_mask, "Err(e) =>")
        .into_iter()
        .next()
        .ok_or_else(|| "aarch64 exec result lacks an Err arm".to_string())?;
    let err_arm = braced_block(exec, &exec_mask, err_offset)
        .ok_or_else(|| "aarch64 exec Err arm is not brace balanced".to_string())?;
    let err_mask = code_mask(err_arm);
    let rollback = call_offsets(err_arm, &err_mask, "restore_ttbr0_after_failed_exec");
    let returns = identifier_offsets(err_arm, &err_mask, "return");
    if rollback.len() != 1
        || returns.is_empty()
        || rollback[0] >= returns[0]
        || !normalized_code(err_arm)
            .contains("restore_ttbr0_after_failed_exec(previous_ttbr0);")
    {
        return Err("aarch64 failed exec can return with the kernel TTBR0 installed".to_string());
    }

    let restore = function_body(source, "restore_ttbr0_after_failed_exec")
        .ok_or_else(|| "missing failed-exec TTBR0 rollback helper".to_string())?;
    let restore_mask = code_mask(restore);
    if restore.matches("\"msr ttbr0_el1, {}\"").count() != 1
        || restore.matches("\"tlbi vmalle1is\"").count() != 1
        || call_offsets(restore, &restore_mask, "set_saved_process_cr3").len() != 1
        || call_offsets(restore, &restore_mask, "set_next_cr3").len() != 1
        || !normalized_code(restore).contains("set_next_cr3(0);")
    {
        return Err("failed-exec TTBR0 rollback does not restore hardware and both return shadows"
            .to_string());
    }

    Ok(())
}

const AARCH64_CONTEXT_SWITCH: &str = "kernel/src/arch_impl/aarch64/context_switch.rs";
const INLINE_ASM_ANCHOR: &str = "global_asm aarch64_inline_schedule_switch";

#[rustfmt::skip]
const INLINE_ASM_X30_SAVES: &[(&str, &str, usize)] = &[
    (AARCH64_CONTEXT_SWITCH, INLINE_ASM_ANCHOR, 1),
];
#[rustfmt::skip]
const INLINE_ELR_OFFSET_ASSERTS: &[(&str, &str, usize)] = &[
    (AARCH64_CONTEXT_SWITCH, "", 1),
];
#[rustfmt::skip]
const INLINE_RESUME_SELECTOR_SITES: &[(&str, &str, usize)] = &[
    (AARCH64_CONTEXT_SWITCH, "fn restore_kernel_context_inline", 1),
];
#[rustfmt::skip]
const CTX596_ORACLE_FAIL_SITES: &[(&str, &str, usize)] = &[
    (AARCH64_CONTEXT_SWITCH, "fn check_inline_save_resume_point", 1),
    (AARCH64_CONTEXT_SWITCH, "fn check_inline_eret_resume_pc", 1),
];
#[rustfmt::skip]
const INLINE_ELR_DIVERGENCE_COUNTER_SITES: &[(&str, &str, usize)] = &[
    (AARCH64_CONTEXT_SWITCH, "", 1),
    (AARCH64_CONTEXT_SWITCH, "fn record_inline_elr_divergence", 1),
];
#[rustfmt::skip]
const FORCE_ERET_DISPATCH_DEFINITIONS: &[(&str, &str, usize)] = &[
    (AARCH64_CONTEXT_SWITCH, "#[cfg(feature=force_eret_dispatch_596)] fn inline_ret_dispatch_info_if_ready", 1),
    (AARCH64_CONTEXT_SWITCH, "#[cfg(not(feature=force_eret_dispatch_596))] fn inline_ret_dispatch_info_if_ready", 1),
];
fn context_switch_sources(source: &str) -> Vec<(String, String)> {
    vec![(AARCH64_CONTEXT_SWITCH.to_owned(), source.to_owned())]
}

fn census_error(actual: &Census, expected: &[(&str, &str, usize)]) -> Result<(), String> {
    validate_census(actual, expected).map_err(|diff| diff.join("\n"))
}

fn literal_offsets(source: &str, literal: &str) -> Vec<usize> {
    source
        .match_indices(literal)
        .map(|(offset, _)| offset)
        .collect()
}

fn statement_bounds(source: &str, mask: &[bool], offset: usize) -> Option<(usize, usize)> {
    let bytes = source.as_bytes();
    let start = (0..offset)
        .rev()
        .find(|index| mask[*index] && matches!(bytes[*index], b';' | b'{' | b'}'))
        .map_or(0, |delimiter| delimiter + 1);
    let end = (offset..bytes.len()).find(|index| mask[*index] && bytes[*index] == b';')?;
    Some((start, end + 1))
}

fn compact_statement_at(source: &str, mask: &[bool], offset: usize) -> Option<String> {
    let (start, end) = statement_bounds(source, mask, offset)?;
    Some(normalized_code(&source[start..end]).replace(' ', ""))
}

fn resume_pc_frame_assignment_offsets(source: &str, mask: &[bool]) -> Vec<usize> {
    assigned_value_offsets(source, mask, "resume_pc")
        .into_iter()
        .filter(|offset| {
            compact_statement_at(source, mask, *offset)
                .is_some_and(|statement| statement.contains("frame.elr=resume_pc"))
        })
        .collect()
}

fn global_asm_body_for_symbol<'a>(source: &'a str, symbol: &str) -> Option<&'a str> {
    let label = source.find(&format!("{symbol}:"))?;
    let invocation = source[..label].rfind("core::arch::global_asm!(")?;
    let raw_open = invocation + source[invocation..label].find("r#\"")? + "r#\"".len();
    let raw_close = source[label..]
        .match_indices("\"#")
        .find_map(|(relative_close, _)| {
            let bytes = source.as_bytes();
            let mut cursor = label + relative_close + "\"#".len();
            while bytes
                .get(cursor)
                .is_some_and(|byte| byte.is_ascii_whitespace())
            {
                cursor += 1;
            }
            let mut closing_parens = 0usize;
            while bytes.get(cursor) == Some(&b')') {
                closing_parens += 1;
                cursor += 1;
                while bytes
                    .get(cursor)
                    .is_some_and(|byte| byte.is_ascii_whitespace())
                {
                    cursor += 1;
                }
            }
            (closing_parens >= 1 && bytes.get(cursor) == Some(&b';'))
                .then_some(label + relative_close)
        })?;
    Some(&source[raw_open..raw_close])
}

const RESUME_PC_GUARD_INCLUDE: &str =
    "kernel/src/arch_impl/aarch64/resume_pc_guard.inc";
const RESUME_PC_ASSEMBLY_ROOT: &str = "kernel/src/arch_impl/aarch64";
const SYSCALL_ENTRY_ASM: &str = "kernel/src/arch_impl/aarch64/syscall_entry.S";
const BOOT_ASM: &str = "kernel/src/arch_impl/aarch64/boot.S";

#[rustfmt::skip]
const RESUME_PC_EL1_INVOCATIONS: &[(&str, &str, usize)] = &[
    (SYSCALL_ENTRY_ASM, "assembly RESUME_PC_EL1_OK", 1),
    (BOOT_ASM, "assembly RESUME_PC_EL1_OK", 2),
    (AARCH64_CONTEXT_SWITCH, "assembly RESUME_PC_EL1_OK", 2),
];

#[rustfmt::skip]
const RESUME_PC_EL0_INVOCATIONS: &[(&str, &str, usize)] = &[
    (SYSCALL_ENTRY_ASM, "assembly RESUME_PC_EL0_OK", 1),
    (BOOT_ASM, "assembly RESUME_PC_EL0_OK", 2),
    (AARCH64_CONTEXT_SWITCH, "assembly RESUME_PC_EL0_OK", 1),
];

#[rustfmt::skip]
const USER_FRAME_ELR_PRODUCERS: &[(&str, &str, usize)] = &[
    (AARCH64_CONTEXT_SWITCH, "fn restore_userspace_context_inline", 1),
    (AARCH64_CONTEXT_SWITCH, "fn setup_first_entry_inline", 1),
];

#[derive(Clone, Debug)]
struct AssemblyMacroInvocation {
    offset: usize,
    arguments: Vec<String>,
}

fn assembly_line_code(line: &str) -> &str {
    line.split_once("//").map_or(line, |(code, _)| code).trim()
}

fn assembly_macro_invocations(source: &str, name: &str) -> Vec<AssemblyMacroInvocation> {
    let mut invocations = Vec::new();
    let mut line_offset = 0usize;
    for line in source.split_inclusive('\n') {
        let code = assembly_line_code(line);
        let first = code.split_whitespace().next();
        if first == Some(name) {
            let arguments = code[name.len()..]
                .split(',')
                .map(str::trim)
                .filter(|argument| !argument.is_empty())
                .map(str::to_owned)
                .collect();
            let name_in_line = line.find(name).expect("assembly macro token in source line");
            invocations.push(AssemblyMacroInvocation {
                offset: line_offset + name_in_line,
                arguments,
            });
        }
        line_offset += line.len();
    }
    invocations
}

fn assembly_macro_census(sources: &[(String, String)], name: &str) -> Census {
    let mut result = Census::new();
    for (path, source) in sources {
        let count = assembly_macro_invocations(source, name).len();
        if count != 0 {
            result.insert((path.clone(), format!("assembly {name}")), count);
        }
    }
    result
}

fn validate_resume_pc_macro_definitions(source: &str) -> Result<(), String> {
    for name in [
        "RESUME_PC_EL1_OK",
        "RESUME_PC_EL0_OK",
        "RESUME_PC_RECORD",
        "RESUME_PC_RECORD_NOFRAME",
    ] {
        let definitions = source
            .lines()
            .map(assembly_line_code)
            .filter(|line| {
                let mut fields = line.split_whitespace();
                fields.next() == Some(".macro")
                    && fields.next().is_some_and(|field| field.trim_end_matches(',') == name)
            })
            .count();
        if definitions != 1 {
            return Err(format!(
                "{RESUME_PC_GUARD_INCLUDE} must define .macro {name} exactly once, found {definitions}"
            ));
        }
    }
    Ok(())
}

fn assembly_macro_body<'a>(source: &'a str, name: &str) -> Option<&'a str> {
    let mut line_offset = 0usize;
    let mut body_start = None;
    for line in source.split_inclusive('\n') {
        let code = assembly_line_code(line);
        if body_start.is_none() {
            let mut fields = code.split_whitespace();
            if fields.next() == Some(".macro")
                && fields
                    .next()
                    .is_some_and(|field| field.trim_end_matches(',') == name)
            {
                body_start = Some(line_offset + line.len());
            }
        } else if code == ".endm" {
            return body_start.map(|start| &source[start..line_offset]);
        }
        line_offset += line.len();
    }
    None
}

fn validate_resume_pc_macro_census(
    sources: &[(String, String)],
    name: &str,
    expected: &[(&str, &str, usize)],
) -> Result<(), String> {
    census_error(&assembly_macro_census(sources, name), expected)
}

fn assembly_line_is_label_or_directive(line: &str) -> bool {
    line.is_empty()
        || line.ends_with(':')
        || line.starts_with('.')
        || line.starts_with("/*")
        || line.starts_with('*')
        || line.starts_with("*/")
}

fn validate_no_private_resume_pc_admission(
    sources: &[(String, String)],
) -> Result<(), String> {
    for (path, source) in sources {
        let invocations = assembly_macro_invocations(source, "RESUME_PC_EL1_OK");
        if invocations.is_empty() {
            continue;
        }
        let resume_pcs: BTreeSet<_> = invocations
            .iter()
            .filter_map(|invocation| invocation.arguments.first().cloned())
            .collect();
        let admission_targets: BTreeSet<_> = invocations
            .iter()
            .filter_map(|invocation| invocation.arguments.last().cloned())
            .collect();

        let mut in_macro = false;
        let mut lines = Vec::new();
        for source_line in source.lines() {
            let line = assembly_line_code(source_line);
            if line.starts_with(".macro ") {
                in_macro = true;
            }
            lines.push((line, in_macro));
            if line == ".endm" {
                in_macro = false;
            }
        }

        for (index, (line, line_in_macro)) in lines.iter().enumerate() {
            if *line_in_macro {
                continue;
            }
            let mut fields = line.split_whitespace();
            if fields.next() != Some("cmp") {
                continue;
            }
            let compared_pc = fields
                .next()
                .map(|operand| operand.trim_end_matches(','));
            if !compared_pc.is_some_and(|pc| resume_pcs.contains(pc)) {
                continue;
            }

            let next_instruction = lines[index + 1..]
                .iter()
                .find(|(candidate, candidate_in_macro)| {
                    !*candidate_in_macro && !assembly_line_is_label_or_directive(candidate)
                })
                .map(|(candidate, _)| *candidate);
            let Some(next_instruction) = next_instruction else {
                continue;
            };
            let mut branch_fields = next_instruction.split_whitespace();
            let branch = branch_fields.next();
            let target = branch_fields
                .next()
                .map(|operand| operand.trim_end_matches(','));
            if matches!(branch, Some("b.hs" | "b.lo"))
                && target.is_some_and(|target| admission_targets.contains(target))
            {
                return Err(format!(
                    "{path} privately admits a resume PC with `{line}` followed by `{next_instruction}`"
                ));
            }
        }
    }
    Ok(())
}

// ── Every ERET is dispositioned (#643) ──────────────────────────────────────
//
// The unification ratchet above catches a consumer that re-implements the
// admission test privately. It cannot see a consumer that performs no
// admission at all, which is the shape of both sites #643 filed. So every
// `eret` under the resume-PC assembly root — `.S` files and the assembly
// carried inside Rust `global_asm!` / `asm!` blocks alike — must carry one of
// two dispositions in its own line comment or the comment block immediately
// above it:
//
//   RESUME_PC_ERET_ADMITTED  the resume PC this instruction consumes passed a
//                            shared admission arm on the way here;
//   RESUME_PC_ERET_EXEMPT    followed by the reason it consumes no stored
//                            resume PC, or why no refusal protocol exists at
//                            this point in boot.
//
// An `eret` carrying neither fails closed, so a newly added bare ERET reddens
// this ratchet with nobody maintaining a list of today's sites; and the counts
// per class are anchored, so relabelling a new site into either class reddens
// it too. This is #643's item 1, its own prescription: census every ERET and
// require each to be admitted or to be an explicitly justified exemption
// recorded as a COUNT anchor — never a name list.

const ERET_ADMITTED_MARKER: &str = "RESUME_PC_ERET_ADMITTED";
const ERET_EXEMPT_MARKER: &str = "RESUME_PC_ERET_EXEMPT";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum EretDisposition {
    Admitted,
    Exempt,
}

impl EretDisposition {
    fn census_item(self) -> &'static str {
        match self {
            EretDisposition::Admitted => "eret admitted",
            EretDisposition::Exempt => "eret exempt",
        }
    }
}

/// Anchored per-file counts of each ERET disposition. `boot.S`'s three
/// exemptions are the two EL2→EL1 drops, which ERET on a link-time constant
/// loaded by `adr`, and #643 site 1, the `tpidr_el1 == 0` early-boot arm that
/// runs before the per-CPU record and the redirect targets a refusal needs
/// exist. #643 site 2, `syscall_return_to_userspace_aarch64`, is gone: it had
/// no call site, and #643 offered delete-or-wire-plus-arm as its resolution.
#[rustfmt::skip]
const ERET_DISPOSITIONS: &[(&str, &str, usize)] = &[
    (AARCH64_CONTEXT_PATH, "eret admitted", 1),
    (AARCH64_CONTEXT_SWITCH, "eret admitted", 1),
    (BOOT_ASM, "eret admitted", 2),
    (BOOT_ASM, "eret exempt", 3),
    (SYSCALL_ENTRY_ASM, "eret admitted", 1),
];

/// Whether a source line's code is the `eret` mnemonic. Assembly under this
/// root lives both in `.S` files and inside Rust string literals, so the
/// mnemonic is read after stripping a line comment, the string quoting and a
/// trailing comma.
fn assembly_line_is_eret(line: &str) -> bool {
    let code = assembly_line_code(line);
    let code = code.strip_suffix(',').unwrap_or(code).trim();
    let code = code.strip_prefix('"').unwrap_or(code);
    let code = code.strip_suffix('"').unwrap_or(code);
    code.split_whitespace().next() == Some("eret")
}

/// Every `eret` in a source, as (1-based line, disposition). The disposition
/// is read from the instruction's own line and from the contiguous run of
/// comment (or blank) lines directly above it, which is where a justification
/// too long for one line goes.
fn eret_disposition_sites(source: &str) -> Vec<(usize, Option<EretDisposition>)> {
    let lines: Vec<&str> = source.lines().collect();
    let mut sites = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if !assembly_line_is_eret(line) {
            continue;
        }
        let mut window = String::from(*line);
        let mut cursor = index;
        while cursor > 0 {
            let candidate = lines[cursor - 1].trim();
            let comment = candidate.is_empty()
                || candidate.starts_with("//")
                || candidate.starts_with("/*")
                || candidate.starts_with('*');
            if !comment {
                break;
            }
            window.push('\n');
            window.push_str(candidate);
            cursor -= 1;
        }
        let disposition = if window.contains(ERET_ADMITTED_MARKER) {
            Some(EretDisposition::Admitted)
        } else if window.contains(ERET_EXEMPT_MARKER) {
            Some(EretDisposition::Exempt)
        } else {
            None
        };
        sites.push((index + 1, disposition));
    }
    sites
}

fn eret_disposition_census(sources: &[(String, String)]) -> Census {
    let mut result = Census::new();
    for (path, source) in sources {
        for (_, disposition) in eret_disposition_sites(source) {
            let Some(disposition) = disposition else {
                continue;
            };
            *result
                .entry((path.clone(), disposition.census_item().to_owned()))
                .or_insert(0) += 1;
        }
    }
    result
}

fn validate_every_eret_carries_a_disposition(
    sources: &[(String, String)],
) -> Result<(), String> {
    for (path, source) in sources {
        for (line, disposition) in eret_disposition_sites(source) {
            if disposition.is_none() {
                return Err(format!(
                    "{path}:{line} ERETs with neither {ERET_ADMITTED_MARKER} nor \
                     {ERET_EXEMPT_MARKER}; an unguarded resume-PC consumer fails closed"
                ));
            }
        }
    }
    Ok(())
}

fn validate_eret_disposition_census(sources: &[(String, String)]) -> Result<(), String> {
    census_error(&eret_disposition_census(sources), ERET_DISPOSITIONS)
}

/// Uses of a shared admission in one source: either assembly macro, or the
/// Rust twin of the EL0 macro that `context.rs` takes before its first-entry
/// ERET. A mention inside a line comment does not count.
fn shared_admission_uses(source: &str) -> usize {
    assembly_macro_invocations(source, "RESUME_PC_EL1_OK").len()
        + assembly_macro_invocations(source, "RESUME_PC_EL0_OK").len()
        + source
            .lines()
            .filter(|line| {
                assembly_line_code(line).contains("resume_pc_is_user_dispatchable(")
            })
            .count()
}

/// An ADMITTED disposition is a claim that a shared admission arm covers the
/// site. A file that makes the claim and holds no shared admission at all has
/// nothing to make it true.
fn validate_admitted_erets_have_a_shared_admission(
    sources: &[(String, String)],
) -> Result<(), String> {
    for (path, source) in sources {
        let admitted = eret_disposition_sites(source)
            .into_iter()
            .filter(|(_, disposition)| *disposition == Some(EretDisposition::Admitted))
            .count();
        if admitted == 0 {
            continue;
        }
        if shared_admission_uses(source) == 0 {
            return Err(format!(
                "{path} claims {admitted} admitted ERET(s) and invokes no shared admission"
            ));
        }
    }
    Ok(())
}

fn direct_user_frame_elr_assignment_offsets(source: &str, mask: &[bool]) -> Vec<usize> {
    assigned_value_offsets(source, mask, "thread.context.elr_el1")
        .into_iter()
        .filter(|offset| {
            compact_statement_at(source, mask, *offset)
                .is_some_and(|statement| statement == "frame.elr=thread.context.elr_el1;")
        })
        .collect()
}

fn validate_user_resume_pc_producers(source: &str) -> Result<(), String> {
    let sources = context_switch_sources(source);
    census_error(
        &census(&sources, direct_user_frame_elr_assignment_offsets),
        USER_FRAME_ELR_PRODUCERS,
    )?;

    for producer in [
        "restore_userspace_context_inline",
        "setup_first_entry_inline",
    ] {
        let body = function_body(source, producer)
            .ok_or_else(|| format!("missing fn {producer}"))?;
        let mask = code_mask(body);
        let guards = call_offsets(body, &mask, "resume_pc_is_user_dispatchable");
        if guards.len() != 1 {
            return Err(format!(
                "{producer} must call resume_pc_is_user_dispatchable exactly once, found {}",
                guards.len()
            ));
        }
        let guard = guards[0];
        let guarded_return = identifier_offsets(body, &mask, "if")
            .into_iter()
            .find_map(|if_offset| {
                let open = (if_offset..body.len())
                    .find(|offset| mask[*offset] && body.as_bytes()[*offset] == b'{')?;
                if !(if_offset < guard && guard < open) {
                    return None;
                }
                let condition = normalized_code(&body[if_offset + "if".len()..open])
                    .replace(' ', "");
                if !condition.starts_with("!resume_pc_is_user_dispatchable(") {
                    return None;
                }
                let block = braced_block(body, &mask, open)?;
                normalized_code(block)
                    .contains("return false;")
                    .then_some(())
            })
            .is_some();
        if !guarded_return {
            return Err(format!(
                "{producer} resume-PC predicate must guard an early return false"
            ));
        }
        let assignments = direct_user_frame_elr_assignment_offsets(body, &mask);
        if assignments.len() != 1 || assignments[0] <= guard {
            return Err(format!(
                "{producer} must assign frame.elr from thread.context.elr_el1 once after its guard"
            ));
        }
    }
    Ok(())
}

fn call_expression_close(source: &str, mask: &[bool], call: usize, name: &str) -> Option<usize> {
    let open = next_code(source, mask, call + name.len())?;
    if source.as_bytes()[open] != b'(' {
        return None;
    }
    let mut depth = 0usize;
    for index in open..source.len() {
        if !mask[index] {
            continue;
        }
        match source.as_bytes()[index] {
            b'(' => depth += 1,
            b')' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

fn validate_user_resume_pc_verdict_consumers(source: &str) -> Result<(), String> {
    let mask = code_mask(source);
    for producer in [
        "restore_userspace_context_inline",
        "setup_first_entry_inline",
    ] {
        let definitions = definition_offsets(source, &mask, producer);
        let [(definition, open)] = definitions.as_slice() else {
            return Err(format!(
                "{producer} must have exactly one definition, found {}",
                definitions.len()
            ));
        };
        let signature = normalized_code(&source[*definition..*open]).replace(' ', "");
        if !signature.contains(")->bool") {
            return Err(format!("{producer} must return bool"));
        }

        let calls: Vec<_> = call_offsets(source, &mask, producer)
            .into_iter()
            .filter(|offset| !preceded_by_keyword(source, &mask, *offset, "fn"))
            .collect();
        if calls.is_empty() {
            return Err(format!("{producer} must have at least one call site"));
        }
        for call in calls {
            let close = call_expression_close(source, &mask, call, producer)
                .ok_or_else(|| format!("unbalanced {producer} call"))?;
            if next_code(source, &mask, close + 1)
                .is_some_and(|next| source.as_bytes()[next] == b';')
            {
                return Err(format!("{producer} verdict is discarded as a statement"));
            }
        }
    }
    Ok(())
}

fn validate_user_resume_pc_predicate_is_independent(source: &str) -> Result<(), String> {
    let body = function_body(source, "resume_pc_is_user_dispatchable")
        .ok_or_else(|| "missing fn resume_pc_is_user_dispatchable".to_string())?;
    let mask = code_mask(body);
    for forbidden in [
        "resume_pc_is_dispatchable",
        "__kernel_text_start",
        "__kernel_text_end",
    ] {
        if !identifier_offsets(body, &mask, forbidden).is_empty() {
            return Err(format!(
                "resume_pc_is_user_dispatchable must not reference {forbidden}"
            ));
        }
    }
    Ok(())
}

fn anchored_count(path: &str, item: &str, count: usize) -> Census {
    let mut result = Census::new();
    if count != 0 {
        result.insert((path.to_owned(), item.to_owned()), count);
    }
    result
}

fn validate_inline_asm_resume_store(source: &str) -> Result<(), String> {
    let asm = global_asm_body_for_symbol(source, "aarch64_inline_schedule_switch")
        .ok_or_else(|| "missing aarch64_inline_schedule_switch global_asm block".to_string())?;
    let x30_saves = asm.matches("stp x29, x30, [x0,").count();
    let resume_stores = asm.matches("str x30, [x0, #264]").count();
    census_error(
        &anchored_count(AARCH64_CONTEXT_SWITCH, INLINE_ASM_ANCHOR, x30_saves),
        INLINE_ASM_X30_SAVES,
    )?;
    if resume_stores < x30_saves {
        return Err(format!(
            "{AARCH64_CONTEXT_SWITCH} :: {INLINE_ASM_ANCHOR} stores x30 in {x30_saves} callee-saved blocks but publishes only {resume_stores} resume PCs"
        ));
    }
    Ok(())
}

fn offset_assert_offsets(source: &str, mask: &[bool]) -> Vec<usize> {
    identifier_offsets(source, mask, "elr_el1")
        .into_iter()
        .filter(|offset| {
            compact_statement_at(source, mask, *offset).is_some_and(|statement| {
                statement
                    == "const_:()=assert!(core::mem::offset_of!(CpuContext,elr_el1)==264);"
            })
        })
        .collect()
}

fn validate_inline_elr_offset_assert(source: &str) -> Result<(), String> {
    let sources = context_switch_sources(source);
    census_error(
        &census(&sources, offset_assert_offsets),
        INLINE_ELR_OFFSET_ASSERTS,
    )
}

fn resume_selector_span(source: &str, mask: &[bool]) -> Option<(usize, usize)> {
    let bytes = source.as_bytes();
    identifier_offsets(source, mask, "resume_pc")
        .into_iter()
        .filter(|offset| preceded_by_keyword(source, mask, *offset, "let"))
        .find_map(|resume_pc| {
            let let_end = previous_code(source, mask, resume_pc)?;
            let start = let_end + 1 - "let".len();
            let end = (resume_pc..bytes.len())
                .find(|index| mask[*index] && bytes[*index] == b';')?
                + 1;
            normalized_code(&source[start..end])
                .replace(' ', "")
                .contains("ifthread.saved_by_inline_schedule")
                .then_some((start, end))
        })
}

fn resume_selector_offsets(source: &str, mask: &[bool], identifier: &str) -> Vec<usize> {
    const SELECTOR: &str = "letresume_pc=ifthread.saved_by_inline_schedule{thread.context.x30}else{thread.context.elr_el1};";
    let Some((start, end)) = resume_selector_span(source, mask) else {
        return Vec::new();
    };
    if normalized_code(&source[start..end]).replace(' ', "") != SELECTOR {
        return Vec::new();
    }
    identifier_offsets(&source[start..end], &mask[start..end], identifier)
        .into_iter()
        .map(|offset| start + offset)
        .collect()
}

fn validate_inline_eret_resume_selector(source: &str) -> Result<(), String> {
    let sources = context_switch_sources(source);
    for identifier in ["saved_by_inline_schedule", "x30", "elr_el1"] {
        census_error(
            &census(&sources, |source, mask| {
                resume_selector_offsets(source, mask, identifier)
            }),
            INLINE_RESUME_SELECTOR_SITES,
        )
        .map_err(|error| format!("resume selector {identifier}: {error}"))?;
    }
    census_error(
        &census(&sources, resume_pc_frame_assignment_offsets),
        INLINE_RESUME_SELECTOR_SITES,
    )
    .map_err(|error| format!("frame ELR assignment: {error}"))?;

    let mut direct_elr_resumes = census(&sources, |source, mask| {
        identifier_offsets(source, mask, "elr_el1")
            .into_iter()
            .filter(|offset| {
                compact_statement_at(source, mask, *offset).is_some_and(|statement| {
                    statement.contains("frame.elr=thread.context.elr_el1")
                })
            })
            .collect()
    });
    direct_elr_resumes.retain(|(_, item), _| item == "fn restore_kernel_context_inline");
    if !direct_elr_resumes.is_empty() {
        return Err(format!(
            "direct inline-ambiguous ERET resume sites remain: {direct_elr_resumes:?}"
        ));
    }
    Ok(())
}

fn definition_census(source: &str, name: &str) -> Census {
    let sources = context_switch_sources(source);
    census(&sources, |source, mask| {
        definition_offsets(source, mask, name)
            .into_iter()
            .map(|(_, brace)| brace)
            .collect()
    })
}

fn definition_is_cfg_gated(source: &str, identifier: &str) -> bool {
    let mask = code_mask(source);
    identifier_offsets(source, &mask, identifier)
        .into_iter()
        .filter(|offset| {
            rendered_item_spans(&item_spans(source, &mask))
                .iter()
                .all(|(open, close, _)| *offset < *open || *offset > *close)
        })
        .any(|offset| {
            statement_bounds(source, &mask, offset).is_some_and(|(start, _)| {
                !code_offsets(&source[start..offset], &mask[start..offset], "#[cfg").is_empty()
            })
        })
}

fn validate_ctx596_oracle_liveness(source: &str) -> Result<(), String> {
    let sources = context_switch_sources(source);
    census_error(
        &census(&sources, |source, _| {
            literal_offsets(source, "CTX596_ORACLE:FAIL")
        }),
        CTX596_ORACLE_FAIL_SITES,
    )?;
    census_error(
        &census(&sources, |source, mask| {
            identifier_offsets(source, mask, "INLINE_ELR_DIVERGENCE")
        }),
        INLINE_ELR_DIVERGENCE_COUNTER_SITES,
    )?;
    if definition_is_cfg_gated(source, "INLINE_ELR_DIVERGENCE") {
        return Err("INLINE_ELR_DIVERGENCE definition is feature-gated".to_string());
    }
    census_error(
        &definition_census(source, "inline_ret_dispatch_info_if_ready"),
        FORCE_ERET_DISPATCH_DEFINITIONS,
    )
}

fn trampoline_repair_offsets(source: &str, mask: &[bool]) -> Vec<usize> {
    identifier_offsets(source, mask, "elr_el1")
        .into_iter()
        .filter(|offset| {
            compact_statement_at(source, mask, *offset).is_some_and(|statement| {
                statement == "old_thread.context.elr_el1=old_thread.context.x30;"
            })
        })
        .collect()
}

fn brace_depth_before(source: &str, mask: &[bool], offset: usize) -> usize {
    source.as_bytes()[..offset]
        .iter()
        .zip(&mask[..offset])
        .fold(0usize, |depth, (byte, code)| {
            if !code {
                depth
            } else {
                match byte {
                    b'{' => depth + 1,
                    b'}' => depth.saturating_sub(1),
                    _ => depth,
                }
            }
        })
}

/// The single identifier passed as the first argument of the call at `offset`,
/// or `None` when the argument is not a bare identifier (possibly with a cast).
fn call_argument_identifier<'a>(source: &'a str, mask: &[bool], offset: usize) -> Option<&'a str> {
    let bytes = source.as_bytes();
    let open = (offset..bytes.len()).find(|index| mask[*index] && bytes[*index] == b'(')?;
    let mut cursor = open + 1;
    while cursor < bytes.len() && (!mask[cursor] || bytes[cursor].is_ascii_whitespace()) {
        cursor += 1;
    }
    let start = cursor;
    while cursor < bytes.len() && mask[cursor] && identifier_byte(bytes[cursor]) {
        cursor += 1;
    }
    (cursor > start).then(|| &source[start..cursor])
}

/// The identifier bound by the first `let <ident> = ... <call>(...)` in `source`.
fn binding_from_call<'a>(source: &'a str, mask: &[bool], call: &str) -> Option<&'a str> {
    let bytes = source.as_bytes();
    for offset in identifier_offsets(source, mask, "let") {
        let mut cursor = offset + "let".len();
        while cursor < bytes.len() && (!mask[cursor] || bytes[cursor].is_ascii_whitespace()) {
            cursor += 1;
        }
        let start = cursor;
        while cursor < bytes.len() && mask[cursor] && identifier_byte(bytes[cursor]) {
            cursor += 1;
        }
        if cursor == start {
            continue;
        }
        let name = &source[start..cursor];
        let statement_end = (cursor..bytes.len()).find(|index| mask[*index] && bytes[*index] == b';')?;
        let initializer = &source[cursor..statement_end];
        let initializer_mask = code_mask(initializer);
        if !call_offsets(initializer, &initializer_mask, call).is_empty() {
            return Some(name);
        }
    }
    None
}

fn braced_block_bounds(source: &str, mask: &[bool], start: usize) -> Option<(usize, usize)> {
    let open =
        (start..source.len()).find(|index| mask[*index] && source.as_bytes()[*index] == b'{')?;
    let block = braced_block(source, mask, start)?;
    Some((open, start + block.len() - 1))
}

fn identifier_starts_at(source: &str, mask: &[bool], offset: usize, identifier: &str) -> bool {
    identifier_offsets(source, mask, identifier)
        .into_iter()
        .any(|candidate| candidate == offset)
}

fn validate_inline_trampoline_repair(source: &str) -> Result<(), String> {
    let trampoline = function_body(source, "inline_schedule_trampoline")
        .ok_or_else(|| "missing fn inline_schedule_trampoline".to_string())?;
    let mask = code_mask(trampoline);
    let bytes = trampoline.as_bytes();

    let fallback_guards: Vec<(usize, usize)> = identifier_offsets(trampoline, &mask, "if")
        .into_iter()
        .filter(|if_offset| {
            brace_depth_before(trampoline, &mask, *if_offset) == 1
                && previous_code(trampoline, &mask, *if_offset)
                    .is_some_and(|before| matches!(bytes[before], b'{' | b'}' | b';'))
        })
        .filter_map(|if_offset| {
            let (open, close) = braced_block_bounds(trampoline, &mask, if_offset)?;
            (normalized_predicate(&trampoline[if_offset + "if".len()..open])
                == "!published")
                .then_some((open, close))
        })
        .collect();
    let &[(fallback_open, fallback_close)] = fallback_guards.as_slice() else {
        return Err(format!(
            "inline_schedule_trampoline must have one top-level unpublished-handoff fallback guard, found {}",
            fallback_guards.len()
        ));
    };

    let mut arms = vec![(
        "unpublished-handoff fallback".to_string(),
        &trampoline[fallback_open + 1..fallback_close],
    )];
    let mut cursor = fallback_close + 1;
    let mut branch_number = 2usize;
    let mut has_final_else = false;
    loop {
        let Some(else_offset) = next_code(trampoline, &mask, cursor) else {
            break;
        };
        if !identifier_starts_at(trampoline, &mask, else_offset, "else") {
            break;
        }
        let after_else = next_code(trampoline, &mask, else_offset + "else".len())
            .ok_or_else(|| "unterminated unpublished-handoff fallback else".to_string())?;
        if identifier_starts_at(trampoline, &mask, after_else, "if") {
            let (open, close) = braced_block_bounds(trampoline, &mask, after_else)
                .ok_or_else(|| "unpublished-handoff fallback else-if has no body".to_string())?;
            arms.push((
                format!("unpublished-handoff fallback branch {branch_number}"),
                &trampoline[open + 1..close],
            ));
            branch_number += 1;
            cursor = close + 1;
            continue;
        }
        if bytes[after_else] != b'{' {
            return Err("unpublished-handoff fallback else has no body".to_string());
        }
        let (_, close) = braced_block_bounds(trampoline, &mask, after_else)
            .ok_or_else(|| "unpublished-handoff fallback else has no body".to_string())?;
        arms.push((
            "published-handoff else".to_string(),
            &trampoline[after_else + 1..close],
        ));
        cursor = close + 1;
        has_final_else = true;
        break;
    }
    if !has_final_else {
        arms.push((
            "published-handoff fallthrough".to_string(),
            &trampoline[cursor..trampoline.len() - 1],
        ));
    }

    for (label, arm) in arms {
        let count = trampoline_repair_offsets(arm, &code_mask(arm)).len();
        if count != 1 {
            return Err(format!(
                "inline_schedule_trampoline {label} arm must carry exactly one old-thread ELR normalization, found {count}"
            ));
        }
    }
    Ok(())
}

#[test]
fn clone_publication_lifecycle_is_closed() {
    let clone = repo_text("kernel/src/syscall/clone.rs");
    assert_eq!(validate_clone_publication_lifecycle(&clone), Ok(()));

    let refusal = clone
        .find("if refuses_init_group_clone(manager, parent_tg_id) {")
        .expect("init-group refusal arm");
    let return_offset = clone[refusal..]
        .find("return SyscallResult::Err(super::errno::EINVAL as u64);")
        .map(|offset| refusal + offset)
        .expect("init-group refusal return");
    let mut nonterminal_refusal = clone.clone();
    nonterminal_refusal.replace_range(
        return_offset..return_offset + "return".len(),
        "let _ignored =",
    );
    assert!(validate_clone_publication_lifecycle(&nonterminal_refusal).is_err());

    // The statement that takes the descriptor references (#3345: the prepared
    // private copy is published, or the table shared).
    let fd_start = clone
        .find("child_process.fd_table = match private_fds {")
        .expect("descriptor publication");
    let fd_end = clone[fd_start..].find("\n    };")
        .map(|offset| fd_start + offset + "\n    };".len()).expect("descriptor assignment ends");
    let fd_arm = &clone[fd_start..fd_end];
    let binding_start = clone.find("let parent_fds =").expect("descriptor snapshot");
    let binding_end = clone[binding_start..].find(".fd_table;")
        .map(|offset| binding_start + offset + ".fd_table;".len()).expect("descriptor binding ends");
    let parent_binding = &clone[binding_start..binding_end];
    let without_fd_copy = clone.replacen(fd_arm, "", 1);
    let early_copy = without_fd_copy.replacen(
        "let kernel_stack =",
        &format!("{fd_arm}\n    let kernel_stack ="),
        1,
    );
    assert_eq!(
        validate_clone_publication_lifecycle(&early_copy),
        Err("sys_clone fd references must be acquired after allocation and before publication".to_string()),
        "fd acquisition before fallible allocation escaped"
    );
    let late_copy = without_fd_copy.replacen(
        "manager.insert_process(row, child_pid, child_process);",
        &format!("manager.insert_process(row, child_pid, child_process);\n    {fd_arm}"),
        1,
    );
    assert_eq!(
        validate_clone_publication_lifecycle(&late_copy),
        Err("sys_clone fd references must be acquired after allocation and before publication".to_string()),
        "fd acquisition after publication escaped"
    );
    let early_unlock = clone.replacen(fd_arm, &format!("drop(manager_guard);\n    {fd_arm}"), 1);
    assert_eq!(
        validate_clone_publication_lifecycle(&early_unlock),
        Err("sys_clone drops manager_guard between clone admission and child publication".to_string()),
        "fd acquisition outside PM escaped"
    );
    let foreign_parent = clone.replacen(
        parent_binding,
        &parent_binding.replace("get_process(parent_pid)", "get_process(child_pid)"),
        1,
    );
    assert_eq!(
        validate_clone_publication_lifecycle(&foreign_parent),
        Err("sys_clone must share/copy the admitted parent's fd table according to CLONE_FILES".to_string()),
        "foreign fd table acquisition escaped"
    );
    let fallible_after_copy = clone.replacen(
        fd_arm,
        &format!("{fd_arm} return SyscallResult::Err(super::errno::ENOMEM as u64);"),
        1,
    );
    assert_eq!(
        validate_clone_publication_lifecycle(&fallible_after_copy),
        Err("sys_clone has a fallible exit after copying descriptor references".to_string()),
        "fallible exit after fd acquisition escaped"
    );
    let direct_copy = clone.replacen(fd_arm, &fd_arm.replace("table.publish()", "parent_fds.clone()"), 1);
    assert!(
        validate_clone_publication_lifecycle(&direct_copy)
            .is_err_and(|error| error.contains("fd-clone=1")),
        "a direct reference-taking table copy escaped"
    );

    let copy_ready = "scheduler_thread.state = crate::task::thread::ThreadState::Ready;";
    let late_copy_ready = clone.replacen(copy_ready, "", 1).replacen(
        "crate::task::scheduler::spawn_admitted(scheduler_thread, admission);",
        &format!("crate::task::scheduler::spawn_admitted(scheduler_thread, admission);\n    {copy_ready}"),
        1,
    );
    assert_eq!(
        validate_clone_publication_lifecycle(&late_copy_ready),
        Err("sys_clone scheduler copy must be bound once, made Ready once and handed only to spawn_admitted".to_string()),
        "a scheduler copy written after its spawn escaped"
    );

    let fd = repo_text("kernel/src/ipc/fd.rs");
    assert_eq!(validate_prepared_fd_copy_takes_no_references(&fd), Ok(()));
    let prepare = fd
        .find("prepared.push((index, entry.prepare_copy()?));")
        .expect("prepare_copy_where pushes prepared entries");
    let mut referencing_prepare = fd.clone();
    referencing_prepare.insert_str(prepare, "add_reference(&entry.kind); ");
    assert_eq!(
        validate_prepared_fd_copy_takes_no_references(&referencing_prepare),
        Err("fd.rs prepare_copy_where takes descriptor references (add_reference)".to_string()),
        "a preparation that takes references escaped"
    );
}

#[test]
fn clone_publication_lifecycle_guard_census_reddens_when_either_arch_guard_removed() {
    // The guard census must fail closed on both architectures: deleting any
    // one exec body's group guard, or its hand-off, must redden it. Prove the
    // four exec bodies singly (4 of 4), for each call.
    let manager = repo_text("kernel/src/process/manager.rs");
    assert_eq!(validate_exec_group_guard_census(&manager), Ok(()));

    let bodies = module_function_bodies(&manager);
    let mut mutated = 0;
    for call in ["self.exec_blocked_by_group(pid)", "old.leave_row()"] {
        for name in ["exec_process", "exec_process_with_argv"] {
            for &body in bodies.get(name).into_iter().flatten() {
                let arch = if body.contains("[ARM64]") {
                    "aarch64"
                } else {
                    "x86"
                };
                let offset = manager
                    .find(body)
                    .unwrap_or_else(|| panic!("{name} ({arch}) body offset"));
                let call_offset = body.find(call).unwrap_or_else(|| {
                    panic!("{name} ({arch}) must make the call {call} before mutation")
                });
                let mut mutant = manager.clone();
                mutant.replace_range(
                    offset + call_offset..offset + call_offset + call.len(),
                    if call.ends_with(';') { "" } else { "false" },
                );
                assert!(
                    validate_exec_group_guard_census(&mutant).is_err(),
                    "deleting {call} from the {arch} {name} must redden the census"
                );
                mutated += 1;
            }
        }
    }
    assert_eq!(mutated, 8, "expected to mutate all four exec bodies' two calls");
}

#[test]
fn unpublished_dispatch_is_retry_only_on_both_architectures() {
    let x86 = repo_text("kernel/src/interrupts/context_switch.rs");
    let x86_refusal = function_body(&x86, "refuse_unpublished_dispatch")
        .expect("missing x86 unpublished-row refusal predicate");
    assert!(identifier_offsets(x86_refusal, &code_mask(x86_refusal), "set_terminated").is_empty());
    assert_eq!(
        validate_aarch64_row_unpublished_dispatch(&repo_text(
            "kernel/src/arch_impl/aarch64/context_switch.rs"
        )),
        Ok(())
    );
}

#[test]
fn aarch64_failed_exec_restores_the_pretransition_ttbr0() {
    let source = repo_text("kernel/src/arch_impl/aarch64/syscall_entry.rs");
    assert_eq!(validate_aarch64_failed_exec_ttbr0_rollback(&source), Ok(()));
}

#[test]
fn aarch64_failed_exec_ttbr0_validator_rejects_missing_rollback() {
    let source = repo_text("kernel/src/arch_impl/aarch64/syscall_entry.rs");
    let mutant = source.replacen(
        "restore_ttbr0_after_failed_exec(previous_ttbr0);",
        "",
        1,
    );
    assert!(validate_aarch64_failed_exec_ttbr0_rollback(&mutant).is_err());
}

#[test]
fn aarch64_inline_save_blocks_publish_their_resume_pc() {
    let source = repo_text(AARCH64_CONTEXT_SWITCH);
    assert_eq!(validate_inline_asm_resume_store(&source), Ok(()));

    let mutant = source.replacen("    str x30, [x0, #264]\n", "", 1);
    assert_ne!(mutant, source, "inline ELR store mutation anchor");
    assert!(validate_inline_asm_resume_store(&mutant).is_err());
}

#[test]
fn shared_resume_pc_macros_each_have_one_definition() {
    let source = repo_text(RESUME_PC_GUARD_INCLUDE);
    assert_eq!(validate_resume_pc_macro_definitions(&source), Ok(()));

    for name in [
        "RESUME_PC_EL1_OK",
        "RESUME_PC_EL0_OK",
        "RESUME_PC_RECORD",
        "RESUME_PC_RECORD_NOFRAME",
    ] {
        let mutant = format!("{source}\n.macro {name}\n.endm\n");
        assert!(
            validate_resume_pc_macro_definitions(&mutant).is_err(),
            "a second .macro {name} definition must fail the definition census"
        );
    }
}

#[test]
fn aarch64_ret_dispatch_refusal_leaves_the_refused_stack_before_custody_stops_naming_it() {
    let source = repo_text(RESUME_PC_GUARD_INCLUDE);
    let noframe = assembly_macro_body(&source, "RESUME_PC_RECORD_NOFRAME")
        .expect("missing RESUME_PC_RECORD_NOFRAME macro body");
    let frame = assembly_macro_body(&source, "RESUME_PC_RECORD")
        .expect("missing RESUME_PC_RECORD macro body");
    let failure = "the ret-dispatch refusal arm must leave the refused thread's kernel stack before the per-CPU words stop naming it";

    let instruction_lines = |body: &str| {
        let mut offset = 0usize;
        body.split_inclusive('\n')
            .filter_map(|line| {
                let line_offset = offset;
                offset += line.len();
                let code = assembly_line_code(line);
                (!assembly_line_is_label_or_directive(code))
                    .then_some((line_offset, code.to_owned()))
            })
            .collect::<Vec<_>>()
    };
    let mov_sp_offsets = |body: &str| {
        instruction_lines(body)
            .into_iter()
            .filter_map(|(offset, code)| {
                let mut fields = code.splitn(2, char::is_whitespace);
                let mnemonic = fields.next()?;
                let destination = fields
                    .next()
                    .and_then(|operands| operands.split(',').next())
                    .map(str::trim);
                (mnemonic == "mov" && destination == Some("sp")).then_some(offset)
            })
            .collect::<Vec<_>>()
    };
    let store_offsets = |body: &str, displacement: &str| {
        instruction_lines(body)
            .into_iter()
            .filter_map(|(offset, code)| {
                let mut fields = code.splitn(2, char::is_whitespace);
                let mnemonic = fields.next()?;
                let operands = fields.next()?.replace(' ', "");
                let destination = operands.split_once(',')?.1;
                let inner = destination.strip_prefix('[')?.strip_suffix(']')?;
                let (base, actual_displacement) = inner.rsplit_once(',')?;
                (mnemonic.starts_with("st")
                    && !base.is_empty()
                    && actual_displacement == displacement)
                    .then_some(offset)
            })
            .collect::<Vec<_>>()
    };

    let noframe_mov_sp = mov_sp_offsets(noframe);
    let noframe_stores_16 = store_offsets(noframe, "#16");
    let noframe_stores_40 = store_offsets(noframe, "#40");
    assert_eq!(noframe_mov_sp.len(), 1, "{failure}: expected exactly one mov to sp");
    assert!(
        !noframe_stores_16.is_empty() && !noframe_stores_40.is_empty(),
        "{failure}: expected stores to both #16 and #40 displacements"
    );
    let pivot = noframe_mov_sp[0];
    assert!(
        noframe_stores_16
            .iter()
            .chain(&noframe_stores_40)
            .all(|store| pivot < *store),
        "{failure}: mov to sp must precede every #16/#40 store"
    );

    assert!(
        mov_sp_offsets(frame).is_empty(),
        "RESUME_PC_RECORD must not move to sp because the ERET epilogue selects SP"
    );
}

/// Locate the `if` statements in `body` whose condition text satisfies
/// `condition_ok`, returning `(condition_text, block_start, block_end)` for each.
/// `block_start` is the offset of the `{` opening the consequent and `block_end`
/// the offset of its matching `}`.
fn guarded_if_blocks<'a>(
    body: &'a str,
    mask: &[bool],
    condition_ok: impl Fn(&str) -> bool,
) -> Vec<(&'a str, usize, usize)> {
    let mut blocks = Vec::new();
    for offset in identifier_offsets(body, mask, "if") {
        let Some((open, close)) = braced_block_bounds(body, mask, offset) else {
            continue;
        };
        let condition = &body[offset + "if".len()..open];
        if condition_ok(condition) {
            blocks.push((condition, open, close));
        }
    }
    blocks
}

#[test]
fn aarch64_refusal_drain_acts_only_on_records_this_cpu_published() {
    let source = repo_text(AARCH64_CONTEXT_SWITCH);
    let body = function_body(&source, "drain_asm_resume_pc_refusals")
        .expect("missing drain_asm_resume_pc_refusals body");
    let mask = code_mask(body);
    let failure = "the drain may only act on records the draining CPU published";

    // Both operands of the guard are DERIVED, not named by this test: the record
    // CPU is whatever identifier indexes the per-CPU record read, and the drain
    // CPU is whatever identifier is bound from this CPU's own id.
    let record_read = call_offsets(body, &mask, "eret_guard_record_full");
    assert_eq!(
        record_read.len(),
        1,
        "{failure}: expected exactly one per-CPU record read"
    );
    let record_cpu_ident = call_argument_identifier(body, &mask, record_read[0])
        .expect("the per-CPU record read must be indexed by an identifier");
    let drain_cpu_ident = binding_from_call(body, &mask, "cpu_id")
        .expect("the drain must bind this CPU's id to an identifier");
    assert_ne!(
        record_cpu_ident, drain_cpu_ident,
        "{failure}: the record CPU and the drain CPU must be distinct identifiers"
    );

    let claim_calls = call_offsets(body, &mask, "eret_guard_claim_source");
    assert_eq!(
        claim_calls.len(),
        1,
        "{failure}: expected exactly one record claim"
    );
    let claim = claim_calls[0];

    // THE SHAPE: an `if` comparing the two, whose consequent both reports the
    // foreign record and leaves the iteration, and which dominates the claim.
    let comparisons = guarded_if_blocks(body, &mask, |condition| {
        let condition_mask = code_mask(condition);
        let mentions = |identifier: &str| {
            !identifier_offsets(condition, &condition_mask, identifier).is_empty()
        };
        let compares = condition.contains("!=") || condition.contains("==");
        compares && mentions(record_cpu_ident) && mentions(drain_cpu_ident)
    });
    assert_eq!(
        comparisons.len(),
        1,
        "{failure}: expected exactly one `if` comparing {record_cpu_ident} against \
         {drain_cpu_ident}; found {}",
        comparisons.len()
    );
    let (_, foreign_open, foreign_close) = comparisons[0];

    let reporter_calls = call_offsets(body, &mask, "report_foreign_resume_pc_refusal");
    assert_eq!(
        reporter_calls.len(),
        1,
        "{failure}: the foreign reporter must have exactly one call site in the drain"
    );
    assert!(
        reporter_calls[0] > foreign_open && reporter_calls[0] < foreign_close,
        "{failure}: the foreign reporter must be reachable only from the CPU comparison"
    );
    let source_mask = code_mask(&source);
    let reporter_file_calls = call_offsets(
        &source,
        &source_mask,
        "report_foreign_resume_pc_refusal",
    )
    .into_iter()
    .filter(|offset| !preceded_by_keyword(&source, &source_mask, *offset, "fn"))
    .collect::<Vec<_>>();
    assert_eq!(
        reporter_file_calls.len(),
        1,
        "{failure}: the foreign reporter must have exactly one call site in the file"
    );
    let continues = identifier_offsets(body, &mask, "continue");
    assert!(
        continues
            .iter()
            .any(|offset| *offset > foreign_open && *offset < foreign_close),
        "{failure}: the foreign branch must leave the iteration"
    );
    assert!(
        claim > foreign_close,
        "{failure}: the CPU comparison must dominate the record claim"
    );

    let calls = |name| {
        let offsets = call_offsets(body, &mask, name);
        assert!(!offsets.is_empty(), "{failure}: missing {name} call");
        offsets
    };
    let record_calls = calls("record_resume_pc_refusal_locked");
    let terminate_calls = calls("set_terminated");
    let dequeue_calls = calls("remove_from_ready_queue");
    for (name, offsets) in [
        (
            "record_resume_pc_refusal_locked",
            record_calls.as_slice(),
        ),
        ("set_terminated", terminate_calls.as_slice()),
        ("remove_from_ready_queue", dequeue_calls.as_slice()),
    ] {
        assert!(
            offsets.iter().all(|offset| *offset > foreign_close),
            "{failure}: {name} must occur after the foreign early-out"
        );
        assert!(
            offsets.iter().all(|offset| *offset > claim),
            "{failure}: {name} must occur after the owner record is claimed"
        );
    }

    assert!(
        !body.contains("FOREIGN"),
        "{failure}: the acting drain body must not carry a FOREIGN verdict"
    );
    let foreign = function_body(&source, "report_foreign_resume_pc_refusal")
        .expect("missing report_foreign_resume_pc_refusal body");
    assert!(
        foreign.contains("FOREIGN_REPORT_ONLY"),
        "{failure}: the FOREIGN-tagged emission must live in the report-only helper"
    );
    let foreign_mask = code_mask(foreign);
    for name in [
        "set_terminated",
        "remove_from_ready_queue",
        "eret_guard_claim_source",
        "with_scheduler",
    ] {
        assert_eq!(
            call_offsets(foreign, &foreign_mask, name).len(),
            0,
            "{failure}: the foreign reporter must not call {name}"
        );
    }
}

#[test]
fn aarch64_refusal_drain_acts_only_after_it_has_departed_the_victim_stack() {
    let source = repo_text(AARCH64_CONTEXT_SWITCH);
    let body = function_body(&source, "drain_asm_resume_pc_refusals")
        .expect("missing drain_asm_resume_pc_refusals body");
    let mask = code_mask(body);
    let failure = "the drain may only act once it has left the victim's kernel stack";

    // DERIVED, not named: every identifier assigned from a kernel-stack
    // containment test, plus anything `let`-bound from one of those.
    let bytes = body.as_bytes();
    let mut departure: BTreeSet<&str> = BTreeSet::new();
    for call in call_offsets(body, &mask, "sp_within_kernel_stack") {
        let statement_start = (0..call)
            .rev()
            .find(|index| mask[*index] && matches!(bytes[*index], b';' | b'{' | b'}'))
            .map(|index| index + 1)
            .unwrap_or(0);
        let mut cursor = statement_start;
        while cursor < call && (!mask[cursor] || bytes[cursor].is_ascii_whitespace()) {
            cursor += 1;
        }
        if body[cursor..call].starts_with("let ") {
            cursor += "let ".len();
            while cursor < call && (!mask[cursor] || bytes[cursor].is_ascii_whitespace()) {
                cursor += 1;
            }
        }
        let start = cursor;
        while cursor < call && mask[cursor] && identifier_byte(bytes[cursor]) {
            cursor += 1;
        }
        if cursor > start {
            departure.insert(&body[start..cursor]);
        }
    }
    assert!(
        !departure.is_empty(),
        "{failure}: the drain must test whether it stands on the victim's kernel stack"
    );
    // One level of alias: `let departed = !on_victim_stack;`.
    for _ in 0..2 {
        let mut discovered: Vec<&str> = Vec::new();
        for offset in identifier_offsets(body, &mask, "let") {
            let mut cursor = offset + "let".len();
            while cursor < bytes.len() && (!mask[cursor] || bytes[cursor].is_ascii_whitespace()) {
                cursor += 1;
            }
            let start = cursor;
            while cursor < bytes.len() && mask[cursor] && identifier_byte(bytes[cursor]) {
                cursor += 1;
            }
            if cursor == start {
                continue;
            }
            let name = &body[start..cursor];
            let Some(end) = (cursor..bytes.len()).find(|index| mask[*index] && bytes[*index] == b';')
            else {
                continue;
            };
            let initializer = &body[cursor..end];
            let initializer_mask = code_mask(initializer);
            if departure.iter().any(|identifier| {
                !identifier_offsets(initializer, &initializer_mask, identifier).is_empty()
            }) {
                discovered.push(name);
            }
        }
        for name in discovered {
            departure.insert(name);
        }
    }

    let guarded = guarded_if_blocks(body, &mask, |condition| {
        let condition_mask = code_mask(condition);
        departure.iter().any(|identifier| {
            !identifier_offsets(condition, &condition_mask, identifier).is_empty()
        })
    });
    assert!(
        !guarded.is_empty(),
        "{failure}: no branch in the drain is controlled by the departure test"
    );

    for name in [
        "set_terminated",
        "record_cpu_state_change",
        "set_current_thread_ptr",
    ] {
        let offsets = call_offsets(body, &mask, name);
        assert!(!offsets.is_empty(), "{failure}: missing {name} call");
        for offset in offsets {
            assert!(
                guarded
                    .iter()
                    .any(|(_, open, close)| offset > *open && offset < *close),
                "{failure}: {name} is not dominated by the departure test"
            );
        }
    }
}

#[test]
fn aarch64_resume_pc_records_publish_their_source_behind_a_store_barrier() {
    let source = repo_text(RESUME_PC_GUARD_INCLUDE);
    let failure = "the record payload has to be visible before the validity word";

    let instruction_lines = |body: &str| {
        let mut offset = 0usize;
        body.split_inclusive('\n')
            .filter_map(|line| {
                let line_offset = offset;
                offset += line.len();
                let code = assembly_line_code(line);
                (!assembly_line_is_label_or_directive(code))
                    .then_some((line_offset, code.to_owned()))
            })
            .collect::<Vec<_>>()
    };

    for name in ["RESUME_PC_RECORD", "RESUME_PC_RECORD_NOFRAME"] {
        let body = assembly_macro_body(&source, name)
            .unwrap_or_else(|| panic!("missing {name} macro body"));
        let instructions = instruction_lines(body);
        let stores = instructions
            .iter()
            .filter_map(|(offset, code)| {
                let mut fields = code.splitn(2, char::is_whitespace);
                let mnemonic = fields.next()?;
                let operands = fields.next()?.replace(' ', "");
                let destination = operands.split_once(',')?.1;
                let inner = destination.strip_prefix('[')?.strip_suffix(']')?;
                let (_base, displacement) = inner.rsplit_once(',')?;
                mnemonic
                    .starts_with("st")
                    .then_some((*offset, displacement.to_owned()))
            })
            .collect::<Vec<_>>();
        let source_stores = stores
            .iter()
            .filter_map(|(offset, displacement)| {
                (displacement == "#PERCPU_ERET_GUARD_SOURCE").then_some(*offset)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            source_stores.len(),
            1,
            "{failure}: {name} must have exactly one source store"
        );
        let barriers = instructions
            .iter()
            .filter_map(|(offset, code)| {
                code.split_whitespace()
                    .next()
                    .is_some_and(|mnemonic| mnemonic.starts_with("dmb"))
                    .then_some(*offset)
            })
            .collect::<Vec<_>>();
        assert!(
            !barriers.is_empty(),
            "{failure}: {name} must contain a store barrier"
        );
        let payload_stores = stores
            .iter()
            .filter_map(|(offset, displacement)| {
                (displacement.starts_with("#PERCPU_ERET_GUARD_")
                    && displacement != "#PERCPU_ERET_GUARD_SOURCE")
                    .then_some(*offset)
            })
            .collect::<Vec<_>>();
        assert!(
            !payload_stores.is_empty(),
            "{failure}: {name} must publish a guard payload"
        );
        assert!(
            barriers.iter().any(|barrier| {
                *barrier < source_stores[0]
                    && payload_stores.iter().all(|store| *store < *barrier)
            }),
            "{failure}: {name} must place the barrier after payload stores and before source"
        );
    }
}

#[test]
fn aarch64_refusal_drain_repoints_this_cpus_current_thread_before_terminating() {
    let source = repo_text(AARCH64_CONTEXT_SWITCH);
    let body = function_body(&source, "drain_asm_resume_pc_refusals")
        .expect("missing drain_asm_resume_pc_refusals body");
    let mask = code_mask(body);
    let failure = "a CPU may not mark its published current thread Terminated while still publishing it";

    let pointer_repoints = call_offsets(body, &mask, "set_current_thread_ptr");
    assert!(
        !pointer_repoints.is_empty(),
        "{failure}: missing current-thread pointer repoint"
    );
    let bytes = body.as_bytes();
    let current_thread_assignments = identifier_offsets(body, &mask, "current_thread")
        .into_iter()
        .filter(|offset| {
            let mut cursor = *offset + "current_thread".len();
            while cursor < bytes.len() && (!mask[cursor] || bytes[cursor].is_ascii_whitespace()) {
                cursor += 1;
            }
            bytes.get(cursor) == Some(&b'=') && bytes.get(cursor + 1) != Some(&b'=')
        })
        .collect::<Vec<_>>();
    assert!(
        !current_thread_assignments.is_empty(),
        "{failure}: missing scheduler current-thread assignment"
    );
    let terminate_calls = call_offsets(body, &mask, "set_terminated");
    assert!(
        !terminate_calls.is_empty(),
        "{failure}: missing termination call"
    );
    assert!(
        pointer_repoints
            .iter()
            .chain(&current_thread_assignments)
            .all(|repoint| terminate_calls.iter().all(|terminate| *repoint < *terminate)),
        "{failure}: every current-thread repoint must precede every termination"
    );
    for counter in [
        "RESUME_PC_CURRENT_DANGLING",
        "RESUME_PC_CURRENT_REPOINTED",
    ] {
        assert!(
            !identifier_offsets(body, &mask, counter).is_empty(),
            "{failure}: missing {counter} census reference"
        );
    }
}

#[test]
fn every_el1_resume_pc_consumer_uses_the_shared_admission_macro() {
    let sources = text_sources_below(RESUME_PC_ASSEMBLY_ROOT);
    assert_eq!(
        validate_resume_pc_macro_census(
            &sources,
            "RESUME_PC_EL1_OK",
            RESUME_PC_EL1_INVOCATIONS,
        ),
        Ok(())
    );
    assert_eq!(validate_no_private_resume_pc_admission(&sources), Ok(()));

    // Derive both the resume-PC register and admission target from each file's
    // macro invocation. The mutation therefore has no pinned line or closed
    // list of today's admission-label names.
    for path in [SYSCALL_ENTRY_ASM, BOOT_ASM, AARCH64_CONTEXT_SWITCH] {
        let mut mutant = sources.clone();
        let (_, source) = mutant
            .iter_mut()
            .find(|(candidate, _)| candidate == path)
            .unwrap_or_else(|| panic!("missing resume-PC assembly source {path}"));
        let invocation = assembly_macro_invocations(source, "RESUME_PC_EL1_OK")
            .into_iter()
            .next()
            .unwrap_or_else(|| panic!("missing RESUME_PC_EL1_OK invocation in {path}"));
        let resume_pc = invocation.arguments.first().expect("resume-PC macro argument");
        let admission = invocation
            .arguments
            .last()
            .expect("resume-PC admission-label argument");
        let line_start = source[..invocation.offset]
            .rfind('\n')
            .map_or(0, |newline| newline + 1);
        source.insert_str(
            line_start,
            &format!("    cmp {resume_pc}, #0x1000\n    b.hs {admission}\n"),
        );
        assert!(
            validate_no_private_resume_pc_admission(&mutant).is_err(),
            "a private cmp/b.hs admission pair in {path} must fail"
        );
    }
}

#[test]
fn every_eret_under_the_resume_pc_root_is_dispositioned() {
    let sources = text_sources_below(RESUME_PC_ASSEMBLY_ROOT);
    assert_eq!(validate_every_eret_carries_a_disposition(&sources), Ok(()));
    assert_eq!(validate_eret_disposition_census(&sources), Ok(()));
    assert_eq!(validate_admitted_erets_have_a_shared_admission(&sources), Ok(()));

    let eret_bearing: Vec<String> = sources
        .iter()
        .filter(|(_, source)| !eret_disposition_sites(source).is_empty())
        .map(|(path, _)| path.clone())
        .collect();
    assert!(
        !eret_bearing.is_empty(),
        "no ERET site found under {RESUME_PC_ASSEMBLY_ROOT}; the census is vacuous"
    );

    for path in &eret_bearing {
        // #643's blind spot, directly: a NEW consumer that ERETs on a stored PC
        // with no admission and no disposition. The unification ratchet passes
        // it silently; this one fails closed.
        let mut bare = sources.clone();
        let (_, source) = bare
            .iter_mut()
            .find(|(candidate, _)| candidate == path)
            .expect("mutated resume-PC source");
        source.push_str("\n    eret\n");
        assert!(
            validate_every_eret_carries_a_disposition(&bare).is_err(),
            "an undispositioned ERET added to {path} must fail"
        );

        // Relabelling the new site into either class is not an escape: both
        // counts are anchored, so the census reddens and the site is re-anchored
        // deliberately.
        for marker in [ERET_ADMITTED_MARKER, ERET_EXEMPT_MARKER] {
            let mut labelled = sources.clone();
            let (_, source) = labelled
                .iter_mut()
                .find(|(candidate, _)| candidate == path)
                .expect("mutated resume-PC source");
            source.push_str(&format!("\n    eret // {marker}: probe\n"));
            assert_eq!(
                validate_every_eret_carries_a_disposition(&labelled),
                Ok(()),
                "a {marker} ERET added to {path} must satisfy the disposition rule"
            );
            assert!(
                validate_eret_disposition_census(&labelled).is_err(),
                "a {marker} ERET added to {path} must move the census"
            );
        }
    }

    // Deleting the disposition from a site that has one is the same failure as
    // never writing it, at every existing site rather than a synthetic one.
    for marker in [ERET_ADMITTED_MARKER, ERET_EXEMPT_MARKER] {
        for path in &eret_bearing {
            let mut stripped = sources.clone();
            let (_, source) = stripped
                .iter_mut()
                .find(|(candidate, _)| candidate == path)
                .expect("mutated resume-PC source");
            if !source.contains(marker) {
                continue;
            }
            *source = source.replace(marker, "RESUME_PC_ERET_UNDISPOSITIONED");
            assert!(
                validate_every_eret_carries_a_disposition(&stripped).is_err(),
                "stripping {marker} from {path} must fail"
            );
        }
    }

    // And an ADMITTED claim is not free-floating: a file that keeps the label
    // but loses every shared admission fails.
    for path in &eret_bearing {
        let mut unadmitted = sources.clone();
        let (_, source) = unadmitted
            .iter_mut()
            .find(|(candidate, _)| candidate == path)
            .expect("mutated resume-PC source");
        if !eret_disposition_sites(source)
            .iter()
            .any(|(_, disposition)| *disposition == Some(EretDisposition::Admitted))
        {
            continue;
        }
        *source = source
            .replace("RESUME_PC_EL1_OK", "REMOVED_RESUME_PC_EL1_OK")
            .replace("RESUME_PC_EL0_OK", "REMOVED_RESUME_PC_EL0_OK")
            .replace("resume_pc_is_user_dispatchable(", "absent_admission_predicate(");
        assert!(
            validate_admitted_erets_have_a_shared_admission(&unadmitted).is_err(),
            "{path} must not claim an admitted ERET with no shared admission"
        );
    }
}

/// #643 site 2 is closed by deletion: `syscall_return_to_userspace_aarch64`
/// ERETed on `x0` with no admission and had no in-kernel call site, and the
/// issue named delete-or-wire-plus-arm as the two acceptable resolutions.
/// Its symbol must not come back without an admission arm coming back with it.
#[test]
fn the_dead_first_entry_eret_entry_point_stays_deleted() {
    for (path, source) in text_sources_below(RESUME_PC_ASSEMBLY_ROOT) {
        assert!(
            !source.contains("syscall_return_to_userspace_aarch64"),
            "{path} names a deleted unguarded ERET entry point"
        );
    }
}

#[test]
fn every_el0_resume_pc_consumer_has_a_shared_admission_arm() {
    let sources = text_sources_below(RESUME_PC_ASSEMBLY_ROOT);
    assert_eq!(
        validate_resume_pc_macro_census(
            &sources,
            "RESUME_PC_EL0_OK",
            RESUME_PC_EL0_INVOCATIONS,
        ),
        Ok(())
    );

    for (path, source) in sources {
        for invocation in assembly_macro_invocations(source, "RESUME_PC_EL0_OK") {
            let mut mutant = sources.clone();
            let (_, mutant_source) = mutant
                .iter_mut()
                .find(|(candidate, _)| candidate == path)
                .expect("mutated resume-PC assembly source");
            mutant_source.replace_range(
                invocation.offset..invocation.offset + "RESUME_PC_EL0_OK".len(),
                "REMOVED_RESUME_PC_EL0_OK",
            );
            assert!(
                validate_resume_pc_macro_census(
                    &mutant,
                    "RESUME_PC_EL0_OK",
                    RESUME_PC_EL0_INVOCATIONS,
                )
                .is_err(),
                "removing any EL0 admission arm from {path} must fail the census"
            );
        }
    }
}

#[test]
fn userspace_resume_pc_producers_refuse_before_publishing_frame_elr() {
    let source = repo_text(AARCH64_CONTEXT_SWITCH);
    assert_eq!(validate_user_resume_pc_producers(&source), Ok(()));

    for producer in [
        "restore_userspace_context_inline",
        "setup_first_entry_inline",
    ] {
        let body = function_body(&source, producer).expect("userspace resume-PC producer");
        let body_start = source.find(body).expect("producer body offset");
        let mask = code_mask(body);
        let guard = call_offsets(body, &mask, "resume_pc_is_user_dispatchable")
            .into_iter()
            .next()
            .expect("producer resume-PC guard");
        let mut missing_guard = source.clone();
        missing_guard.replace_range(
            body_start + guard..body_start + guard + "resume_pc_is_user_dispatchable".len(),
            "removed_resume_pc_is_user_dispatchable",
        );
        assert!(
            validate_user_resume_pc_producers(&missing_guard).is_err(),
            "deleting {producer}'s guard must fail"
        );

        let assignment = "frame.elr = thread.context.elr_el1;";
        let assignment_in_body = body.find(assignment).expect("producer ELR assignment");
        let mut write_first = source.clone();
        write_first.replace_range(
            body_start + assignment_in_body..body_start + assignment_in_body + assignment.len(),
            "",
        );
        let body_open = body_start + body.find('{').expect("producer body brace") + 1;
        write_first.insert_str(body_open, &format!("\n    {assignment}"));
        assert!(
            validate_user_resume_pc_producers(&write_first).is_err(),
            "moving {producer}'s frame.elr assignment above its guard must fail"
        );
    }
}

#[test]
fn every_userspace_resume_pc_producer_verdict_is_consumed() {
    let source = repo_text(AARCH64_CONTEXT_SWITCH);
    assert_eq!(validate_user_resume_pc_verdict_consumers(&source), Ok(()));
    let mask = code_mask(&source);

    for producer in [
        "restore_userspace_context_inline",
        "setup_first_entry_inline",
    ] {
        for call in call_offsets(&source, &mask, producer)
            .into_iter()
            .filter(|offset| !preceded_by_keyword(&source, &mask, *offset, "fn"))
        {
            let close = call_expression_close(&source, &mask, call, producer)
                .expect("producer call expression");
            let mut mutant = source.clone();
            mutant.insert(close + 1, ';');
            assert!(
                validate_user_resume_pc_verdict_consumers(&mutant).is_err(),
                "turning a {producer} call site into a bare statement must fail"
            );
        }
    }
}

#[test]
fn userspace_resume_pc_predicate_stays_outside_the_kernel_text_window() {
    let source = repo_text(AARCH64_CONTEXT_SWITCH);
    assert_eq!(validate_user_resume_pc_predicate_is_independent(&source), Ok(()));

    // Parallels identity-maps kernel text around 0x4020_0000, overlapping the
    // 0x4000_0000/0x4100_0000 ranges where userspace programs are linked. The
    // EL0 predicate uses its separate user-address bounds in the check below.
    let body = function_body(&source, "resume_pc_is_user_dispatchable")
        .expect("userspace resume-PC predicate");
    let body_start = source.find(body).expect("userspace predicate body offset");
    let expression = body.find("addr >=").expect("userspace predicate expression");
    let mut mutant = source.clone();
    mutant.insert_str(
        body_start + expression,
        "resume_pc_is_dispatchable(addr) && ",
    );
    assert!(validate_user_resume_pc_predicate_is_independent(&mutant).is_err());
}

#[test]
fn aarch64_inline_elr_slot_has_one_durable_layout_assert() {
    let source = repo_text(AARCH64_CONTEXT_SWITCH);
    assert_eq!(validate_inline_elr_offset_assert(&source), Ok(()));

    let mutant = source.replacen(
        "const _: () = assert!(core::mem::offset_of!(CpuContext, elr_el1) == 264);\n",
        "",
        1,
    );
    assert_ne!(mutant, source, "inline ELR offset mutation anchor");
    assert!(validate_inline_elr_offset_assert(&mutant).is_err());
}

#[test]
fn aarch64_eret_resume_selection_disambiguates_inline_saves() {
    let source = repo_text(AARCH64_CONTEXT_SWITCH);
    assert_eq!(validate_inline_eret_resume_selector(&source), Ok(()));

    let mutant = source.replacen(
        "let resume_pc = if thread.saved_by_inline_schedule {",
        "let resume_pc = if false && thread.saved_by_inline_schedule {",
        1,
    );
    assert_ne!(mutant, source, "inline resume selector mutation anchor");
    assert!(validate_inline_eret_resume_selector(&mutant).is_err());
}

#[test]
fn ctx596_oracles_are_permanent_while_forcing_stays_feature_gated() {
    let source = repo_text(AARCH64_CONTEXT_SWITCH);
    assert_eq!(validate_ctx596_oracle_liveness(&source), Ok(()));

    let missing_oracle = source.replacen("CTX596_ORACLE:FAIL", "CTX596_ORACLE:REMOVED", 1);
    assert_ne!(missing_oracle, source, "CTX596 oracle mutation anchor");
    assert!(validate_ctx596_oracle_liveness(&missing_oracle).is_err());

    let gated_oracle = source.replacen(
        "#[inline(always)]\nfn check_inline_save_resume_point",
        "#[cfg(feature = \"force_eret_dispatch_596\")]\n#[inline(always)]\nfn check_inline_save_resume_point",
        1,
    );
    assert_ne!(gated_oracle, source, "CTX596 oracle cfg mutation anchor");
    assert!(validate_ctx596_oracle_liveness(&gated_oracle).is_err());

    let gated_counter = source.replacen(
        "crate::define_trace_counter!(\n    INLINE_ELR_DIVERGENCE,",
        "#[cfg(feature = \"force_eret_dispatch_596\")]\ncrate::define_trace_counter!(\n    INLINE_ELR_DIVERGENCE,",
        1,
    );
    assert_ne!(gated_counter, source, "CTX596 counter cfg mutation anchor");
    assert!(validate_ctx596_oracle_liveness(&gated_counter).is_err());

    let ungated_forcing = source.replacen(
        "#[cfg(feature = \"force_eret_dispatch_596\")]\nfn inline_ret_dispatch_info_if_ready",
        "fn inline_ret_dispatch_info_if_ready",
        1,
    );
    assert_ne!(
        ungated_forcing, source,
        "CTX596 forced-dispatch cfg mutation anchor"
    );
    assert!(validate_ctx596_oracle_liveness(&ungated_forcing).is_err());
}

#[test]
fn inline_schedule_trampoline_retains_the_redundant_elr_guard() {
    let source = repo_text(AARCH64_CONTEXT_SWITCH);
    assert_eq!(validate_inline_trampoline_repair(&source), Ok(()));

    let repair = "old_thread.context.elr_el1 = old_thread.context.x30;";
    let fallback_repair = source
        .find(repair)
        .expect("inline trampoline fallback repair mutation anchor");
    let normal_repair = source
        .rfind(repair)
        .expect("inline trampoline normal repair mutation anchor");
    assert_ne!(
        fallback_repair, normal_repair,
        "inline trampoline repair arms must have distinct anchors"
    );

    let mut missing_fallback_repair = source.clone();
    missing_fallback_repair.replace_range(fallback_repair..fallback_repair + repair.len(), "");
    assert!(validate_inline_trampoline_repair(&missing_fallback_repair).is_err());

    let mut missing_normal_repair = source.clone();
    missing_normal_repair.replace_range(normal_repair..normal_repair + repair.len(), "");
    assert!(validate_inline_trampoline_repair(&missing_normal_repair).is_err());

    let third_arm_without_repair = source.replacen(
        "    }\n\n    let sched = &mut guard;",
        "    } else if old_id == new_id {\n        core::hint::spin_loop();\n    }\n\n    let sched = &mut guard;",
        1,
    );
    assert_ne!(
        third_arm_without_repair, source,
        "inline trampoline third-arm mutation anchor"
    );
    assert!(validate_inline_trampoline_repair(&third_arm_without_repair).is_err());
}

#[test]
fn no_cr3_dispatch_fails_closed() {
    let source = repo_text("kernel/src/interrupts/context_switch.rs");
    assert_eq!(validate_no_cr3_dispatch_fails_closed(&source), Ok(()));
}

#[test]
fn no_cr3_dispatch_validator_rejects_warn_only_arm() {
    let source = repo_text("kernel/src/interrupts/context_switch.rs");
    let mutant = mutate_function(
        &source,
        "dispatch_root",
        "        USERSPACE_DISPATCH_NO_CR3_REFUSED.fetch_add(1, Ordering::Relaxed);\n",
        "        log::warn!(\"Process has no page table!\");\n",
    );
    assert!(validate_no_cr3_dispatch_fails_closed(&mutant).is_err());
}

#[test]
fn no_cr3_dispatch_validator_rejects_missing_return() {
    let source = repo_text("kernel/src/interrupts/context_switch.rs");
    let mutant = mutate_function(
        &source,
        "restore_userspace_thread_context",
        "            refuse_user_dispatch(thread_id, resume_thread_id, refusal, false, interrupt_frame);\n            return;\n",
        "            refuse_user_dispatch(thread_id, resume_thread_id, refusal, false, interrupt_frame);\n            0\n",
    );
    assert!(validate_no_cr3_dispatch_fails_closed(&mutant).is_err());
}

#[test]
fn no_cr3_dispatch_validator_rejects_scheduler_only_termination() {
    let source = repo_text("kernel/src/interrupts/context_switch.rs");
    let mutant = mutate_function(
        &source,
        "refuse_user_dispatch",
        "            scheduler::switch_to_idle();\n            trace_dispatch_abandon(if in_kernel {\n                DispatchAbandonSite::IdleNoCr3Blocked",
        "            trace_dispatch_abandon(if in_kernel {\n                DispatchAbandonSite::IdleNoCr3Blocked",
    );
    assert!(validate_no_cr3_dispatch_fails_closed(&mutant).is_err());
}

#[test]
fn userspace_fault_termination_returns_on_the_idle_thread_stack() {
    let source = repo_text("kernel/src/interrupts.rs");
    assert_eq!(validate_fault_idle_return_source(&source), Ok(()));
}

#[test]
fn userspace_fault_idle_return_validator_rejects_private_stack_derivation() {
    let kernel_stack_mutant = r#"
        fn page_fault_handler(mut stack_frame: InterruptStackFrame) {
            switch_to_idle();
            setup_idle_return(&mut stack_frame);
            let idle_stack = crate::per_cpu::kernel_stack_top();
            stack_frame.as_mut().update(|frame| {
                frame.stack_pointer = VirtAddr::new(idle_stack);
            });
        }

        fn general_protection_fault_handler(mut stack_frame: InterruptStackFrame) {
            switch_to_idle();
            setup_idle_return(&mut stack_frame);
        }
    "#;
    assert!(validate_fault_idle_return_source(kernel_stack_mutant).is_err());

    let ist_stack_mutant = r#"
        fn page_fault_handler(mut stack_frame: InterruptStackFrame) {
            switch_to_idle();
            setup_idle_return(&mut stack_frame);
        }

        fn general_protection_fault_handler(mut stack_frame: InterruptStackFrame) {
            switch_to_idle();
            setup_idle_return(&mut stack_frame);
            let current_rsp: u64;
            core::arch::asm!("mov {}, rsp", out(reg) current_rsp);
            stack_frame.as_mut().update(|frame| {
                frame.stack_pointer = VirtAddr::new(current_rsp + 256);
            });
        }
    "#;
    assert!(validate_fault_idle_return_source(ist_stack_mutant).is_err());

    let helper_kernel_stack_mutant = r#"
        fn end_faulting_user_thread(stack_frame: &mut InterruptStackFrame) {
            switch_to_idle();
            setup_idle_return(stack_frame);
            let idle_stack = crate::per_cpu::kernel_stack_top();
            stack_frame.as_mut().update(|frame| {
                frame.stack_pointer = VirtAddr::new(idle_stack);
            });
        }

        fn page_fault_handler(mut stack_frame: InterruptStackFrame) {
            end_faulting_user_thread(&mut stack_frame);
        }

        fn general_protection_fault_handler(mut stack_frame: InterruptStackFrame) {
            switch_to_idle();
            setup_idle_return(&mut stack_frame);
        }
    "#;
    assert!(validate_fault_idle_return_source(helper_kernel_stack_mutant).is_err());

    let helper_ist_stack_mutant = r#"
        fn end_faulting_user_thread(stack_frame: &mut InterruptStackFrame) {
            switch_to_idle();
            let current_rsp: u64;
            core::arch::asm!("mov {}, rsp", out(reg) current_rsp);
            stack_frame.as_mut().update(|frame| {
                frame.stack_pointer = VirtAddr::new(current_rsp + 256);
            });
        }

        fn page_fault_handler(mut stack_frame: InterruptStackFrame) {
            end_faulting_user_thread(&mut stack_frame);
        }

        fn general_protection_fault_handler(mut stack_frame: InterruptStackFrame) {
            switch_to_idle();
            setup_idle_return(&mut stack_frame);
        }
    "#;
    assert!(validate_fault_idle_return_source(helper_ist_stack_mutant).is_err());

    let no_idle_return_mutant = r#"
        fn page_fault_handler(mut stack_frame: InterruptStackFrame) {
            switch_to_idle();
        }

        fn general_protection_fault_handler(mut stack_frame: InterruptStackFrame) {
            switch_to_idle();
            setup_idle_return(&mut stack_frame);
        }
    "#;
    assert!(validate_fault_idle_return_source(no_idle_return_mutant).is_err());

    let helper_shape = r#"
        fn end_faulting_user_thread(stack_frame: &mut InterruptStackFrame) {
            switch_to_idle();
            setup_idle_return(stack_frame);
        }

        fn page_fault_handler(mut stack_frame: InterruptStackFrame) {
            end_faulting_user_thread(&mut stack_frame);
        }

        fn general_protection_fault_handler(mut stack_frame: InterruptStackFrame) {
            switch_to_idle();
            setup_idle_return(&mut stack_frame);
        }
    "#;
    assert_eq!(validate_fault_idle_return_source(helper_shape), Ok(()));
}

fn validate_coherent_rsp0_publishers(source: &str) -> Result<(), String> {
    let mask = code_mask(source);
    if !identifier_offsets(source, &mask, "set_kernel_stack").is_empty() {
        return Err("context_switch.rs still calls the TSS-only RSP0 writer".to_string());
    }
    let first_entry = function_body(source, "setup_first_userspace_entry")
        .ok_or_else(|| "missing fn setup_first_userspace_entry".to_string())?;
    let first_entry_mask = code_mask(first_entry);
    if identifier_offsets(first_entry, &first_entry_mask, "update_tss_rsp0").is_empty() {
        return Err(
            "first userspace entry does not publish RSP0 through per-CPU state".to_string(),
        );
    }
    Ok(())
}

#[test]
fn every_context_switch_rsp0_publish_updates_tss_and_per_cpu_cache() {
    let source = repo_text("kernel/src/interrupts/context_switch.rs");
    assert_eq!(validate_coherent_rsp0_publishers(&source), Ok(()));
}

#[test]
fn rsp0_publisher_validator_rejects_a_tss_only_first_entry_write() {
    let synthetic = r#"
        fn setup_first_userspace_entry(kernel_stack_top: VirtAddr) {
            crate::gdt::set_kernel_stack(kernel_stack_top);
        }
        fn another_restore(kernel_stack_top: VirtAddr) {
            crate::per_cpu::update_tss_rsp0(kernel_stack_top.as_u64());
        }
    "#;
    assert!(validate_coherent_rsp0_publishers(synthetic).is_err());
}

fn validate_interrupt_return_scheduler_acquisitions(source: &str) -> Result<(), String> {
    let check = function_body(source, "check_need_resched_and_switch")
        .ok_or_else(|| "missing fn check_need_resched_and_switch".to_string())?;
    let pair_start = check
        .find("let (blocked_in_syscall, old_thread_is_user, old_thread_terminated) =")
        .ok_or_else(|| "old-thread fields are not read in one acquisition".to_string())?;
    let pair_end = check[pair_start..]
        .find("if from_userspace {")
        .map(|offset| pair_start + offset)
        .ok_or_else(|| "missing from-userspace branch after old-thread read".to_string())?;
    let pair = &check[pair_start..pair_end];
    if pair
        .matches("scheduler::with_thread_mut(old_thread_id")
        .count()
        != 1
        || !pair.contains("thread.blocked_in_syscall")
        || !pair.contains("thread.privilege == ThreadPrivilege::User")
        || !pair.contains("thread.state == crate::task::thread::ThreadState::Terminated")
    {
        return Err("old-thread fields require more than one scheduler acquisition".to_string());
    }

    // The incoming thread is made current, and everything its routing needs
    // is read, in one scheduler acquisition: `scheduler::switch_in`, which
    // makes it the per-CPU current thread under the lock it reads it with.
    let switch = function_body(source, "switch_to_thread")
        .ok_or_else(|| "missing fn switch_to_thread".to_string())?;
    let switch_mask = code_mask(switch);
    let compact_switch = normalized_code(switch).replace(' ', "");
    let acquisitions = ["with_scheduler", "with_thread_mut", "lock_scheduler", "switch_in"]
        .iter()
        .map(|name| call_offsets(switch, &switch_mask, name).len())
        .sum::<usize>();
    let idle_context_reads = compact_switch
        .matches("scheduler::with_thread_mut(thread_id,|thread|{letidle_loop_addr")
        .count();
    if acquisitions - idle_context_reads != 1
        || !compact_switch.contains(
            "letincoming=scheduler::switch_in(Some(resume_thread_id),thread_id,|thread,is_idle|{",
        )
        || !compact_switch.contains(
            "resumes_in_kernel:thread.blocked_in_syscall||saved_context_is_kernel_frame(thread),",
        )
        || !switch_in_publishes_current_thread()
    {
        return Err(
            "the incoming thread's routing fields take more than one scheduler acquisition"
                .to_string(),
        );
    }
    // The saved-frame predicate reads the row it is handed and takes no lock.
    let helper = function_body(source, "saved_context_is_kernel_frame")
        .ok_or_else(|| "missing fn saved_context_is_kernel_frame".to_string())?;
    let helper_mask = code_mask(helper);
    for lock in ["with_scheduler", "with_thread_mut", "try_manager", "poll_manager", "manager", "lock"] {
        if !call_offsets(helper, &helper_mask, lock).is_empty() {
            return Err("saved-frame helper takes a lock of its own".to_string());
        }
    }
    Ok(())
}

fn validate_abort_dispatch_preserves_resume_state(source: &str) -> Result<(), String> {
    let body = function_body(source, "abort_dispatch_and_resume")
        .ok_or_else(|| "missing fn abort_dispatch_and_resume".to_string())?;
    let mask = code_mask(body);
    let bytes = body.as_bytes();

    let guard = identifier_offsets(body, &mask, "let")
        .into_iter()
        .find_map(|let_offset| {
            let mut cursor = let_offset + "let".len();
            while cursor < bytes.len() && (!mask[cursor] || bytes[cursor].is_ascii_whitespace()) {
                cursor += 1;
            }
            let name_start = cursor;
            while cursor < bytes.len() && mask[cursor] && identifier_byte(bytes[cursor]) {
                cursor += 1;
            }
            if cursor == name_start {
                return None;
            }
            let binding_end =
                (cursor..bytes.len()).find(|offset| mask[*offset] && bytes[*offset] == b';')?;
            let binding = &body[cursor..binding_end];
            let normalized_binding = normalized_code(binding);
            (normalized_binding.contains("thread.state")
                && normalized_binding.contains("ThreadState::Ready"))
            .then(|| body[name_start..cursor].to_string())
        })
        .ok_or_else(|| {
            "resume-thread runnable guard does not derive from thread.state and ThreadState::Ready"
                .to_string()
        })?;

    let guarded_blocks: Vec<_> = identifier_offsets(body, &mask, "if")
        .into_iter()
        .filter_map(|if_offset| {
            let block = braced_block(body, &mask, if_offset)?;
            let open =
                (if_offset..bytes.len()).find(|offset| mask[*offset] && bytes[*offset] == b'{')?;
            let condition = &body[if_offset + "if".len()..open];
            let condition_mask = code_mask(condition);
            (!identifier_offsets(condition, &condition_mask, &guard).is_empty())
                .then_some((open + 1, if_offset + block.len() - 1))
        })
        .collect();
    if guarded_blocks.is_empty() {
        return Err(format!(
            "resume-thread runnable guard `{guard}` does not control an if block"
        ));
    }
    let inside_guard = |offset: usize| {
        guarded_blocks
            .iter()
            .any(|(start, end)| *start <= offset && offset < *end)
    };

    let running_transitions = identifier_offsets(body, &mask, "set_running");
    if running_transitions.is_empty() {
        return Err("abort rollback never transitions a runnable resume thread".to_string());
    }
    if running_transitions
        .into_iter()
        .any(|offset| !inside_guard(offset))
    {
        return Err("resume-thread set_running is outside the runnable guard".to_string());
    }

    let resume_dequeues: Vec<_> = identifier_offsets(body, &mask, "per_cpu_queues")
        .into_iter()
        .filter(|queue_offset| {
            let statement_end = (*queue_offset..bytes.len())
                .find(|offset| mask[*offset] && bytes[*offset] == b';')
                .unwrap_or(bytes.len());
            let statement = &body[*queue_offset..statement_end];
            let statement_mask = code_mask(statement);
            !identifier_offsets(statement, &statement_mask, "resume_thread_id").is_empty()
                && !identifier_offsets(statement, &statement_mask, "remove").is_empty()
        })
        .collect();
    if resume_dequeues.is_empty() {
        return Err("abort rollback does not dequeue a runnable resume thread".to_string());
    }
    if resume_dequeues
        .into_iter()
        .any(|offset| !inside_guard(offset))
    {
        return Err("resume-thread queue removal is outside the runnable guard".to_string());
    }
    Ok(())
}

/// E2.9: an x86 interrupt return writes no frame and delivers no signal; the
/// return-to-user continuation does (`signal::user_work::deliver_x86`), in
/// task context. Its Terminated arm abandons the return to Ring 3
/// (`abandon_syscall_return`: the thread is marked terminated and halts until
/// the scheduler switches it out), with no rollback and no return before
/// it.
fn validate_terminated_signal_dispatch_switches_to_idle(source: &str) -> Result<(), String> {
    let body = function_body(source, "deliver_x86")
        .ok_or_else(|| "missing fn deliver_x86".to_string())?;
    let mask = code_mask(body);
    let bytes = body.as_bytes();
    let arm = identifier_offsets(body, &mask, "Terminated")
        .into_iter()
        .find_map(|terminated_offset| {
            let prefix_start = terminated_offset.saturating_sub(160);
            let pattern_end = terminated_offset + "Terminated".len();
            if !normalized_code(&body[prefix_start..pattern_end])
                .contains("SignalDeliveryResult::Terminated")
            {
                return None;
            }
            let equals = (pattern_end..bytes.len())
                .find(|offset| mask[*offset] && bytes[*offset] == b'=')?;
            let arrow = (equals + 1..bytes.len())
                .find(|offset| mask[*offset] && !bytes[*offset].is_ascii_whitespace())?;
            if bytes[arrow] != b'>' {
                return None;
            }
            braced_block(body, &mask, arrow + 1)
        })
        .ok_or_else(|| {
            "deliver_x86 has no SignalDeliveryResult::Terminated arm".to_string()
        })?;
    let arm_mask = code_mask(arm);

    if !identifier_offsets(arm, &arm_mask, "abort_dispatch_and_resume").is_empty() {
        return Err("Terminated arm rolls back scheduler bookkeeping".to_string());
    }
    let switch_offset = identifier_offsets(arm, &arm_mask, "abandon_syscall_return")
        .first()
        .copied()
        .ok_or_else(|| "Terminated arm does not abandon the return to user mode".to_string())?;
    if identifier_offsets(arm, &arm_mask, "return")
        .first()
        .is_some_and(|return_offset| *return_offset < switch_offset)
    {
        return Err("Terminated arm returns before abandoning the return to user mode".to_string());
    }
    Ok(())
}

fn validate_rollback_return_alternation(region: &str, description: &str) -> Result<(), String> {
    let region_mask = code_mask(region);
    let mut sequence: Vec<_> =
        identifier_offsets(region, &region_mask, "abort_dispatch_and_resume")
            .into_iter()
            .map(|offset| (offset, "abort_dispatch_and_resume"))
            .chain(
                identifier_offsets(region, &region_mask, "switch_to_idle")
                    .into_iter()
                    .map(|offset| (offset, "switch_to_idle")),
            )
            .chain(
                identifier_offsets(region, &region_mask, "return")
                    .into_iter()
                    .map(|offset| (offset, "return")),
            )
            .collect();
    sequence.sort_unstable_by_key(|(offset, _)| *offset);

    if !sequence
        .iter()
        .any(|(_, identifier)| *identifier == "return")
    {
        return Err(format!(
            "{description} contains no early return to validate"
        ));
    }
    for (index, (_, identifier)) in sequence.iter().enumerate() {
        let valid = if index % 2 == 0 {
            matches!(*identifier, "abort_dispatch_and_resume" | "switch_to_idle")
        } else {
            *identifier == "return"
        };
        if !valid {
            let expected = if index % 2 == 0 {
                "abort_dispatch_and_resume or switch_to_idle"
            } else {
                "return"
            };
            return Err(format!(
                "{description} rollback/return sequence item {index} is `{identifier}`, expected `{expected}`"
            ));
        }
    }
    if sequence.len() % 2 != 0 {
        return Err(format!(
            "{description} has a dispatch commitment without a following return"
        ));
    }
    Ok(())
}

fn validate_save_failure_rollback(source: &str) -> Result<(), String> {
    let body = function_body(source, "check_need_resched_and_switch")
        .ok_or_else(|| "missing fn check_need_resched_and_switch".to_string())?;
    let pair_start = body
        .find("let (blocked_in_syscall, old_thread_is_user, old_thread_terminated) =")
        .ok_or_else(|| "missing old-thread field binding before save region".to_string())?;
    let save_start = body[pair_start..]
        .find("if from_userspace {")
        .map(|offset| pair_start + offset)
        .ok_or_else(|| "missing from-userspace save branch after old-thread binding".to_string())?;

    let save_tail = &body[save_start..];
    let save_tail_mask = code_mask(save_tail);
    let switch_offset = identifier_offsets(save_tail, &save_tail_mask, "switch_to_thread")
        .into_iter()
        .find(|offset| {
            let mut cursor = *offset + "switch_to_thread".len();
            while cursor < save_tail.len()
                && (!save_tail_mask[cursor] || save_tail.as_bytes()[cursor].is_ascii_whitespace())
            {
                cursor += 1;
            }
            save_tail.as_bytes().get(cursor) == Some(&b'(')
        })
        .ok_or_else(|| "missing switch_to_thread call after save region".to_string())?;

    validate_rollback_return_alternation(&save_tail[..switch_offset], "save region")
}

/// `scheduler::switch_in` makes the incoming thread the per-CPU current thread
/// in both of its arms: under this CPU's run-queue lock (`rq::switch_in`) and
/// under the whole scheduler.
fn switch_in_publishes_current_thread() -> bool {
    let scheduler = repo_text("kernel/src/task/scheduler.rs");
    let rq = repo_text("kernel/src/task/scheduler/rq.rs");
    let whole = function_body(&scheduler, "switch_in").map(|body| normalized_code(body).replace(' ', ""));
    let local = function_body(&rq, "switch_in").map(|body| normalized_code(body).replace(' ', ""));
    whole.is_some_and(|body| {
        body.contains("rq::switch_in(&mutlocal,outgoing,incoming,")
            && body.contains("crate::per_cpu::set_current_thread(thread_ptr);")
    }) && local.is_some_and(|body| body.contains("crate::per_cpu::set_current_thread(threadas*mutThread);"))
}

fn validate_switch_dispatch_rollback(source: &str) -> Result<(), String> {
    let body = function_body(source, "switch_to_thread")
        .ok_or_else(|| "missing fn switch_to_thread".to_string())?;
    let body_mask = code_mask(body);
    // The dispatch is committed where the incoming thread becomes the per-CPU
    // current thread, inside `scheduler::switch_in`.
    let committed_start = call_offsets(body, &body_mask, "switch_in")
        .first()
        .copied()
        .ok_or_else(|| {
            "switch_to_thread has no switch_in dispatch-commit anchor".to_string()
        })?;

    validate_rollback_return_alternation(
        &body[committed_start..],
        "switch_to_thread committed region",
    )
}

#[test]
fn interrupt_return_reads_each_thread_in_one_acquisition() {
    let source = repo_text("kernel/src/interrupts/context_switch.rs");
    assert_eq!(
        validate_interrupt_return_scheduler_acquisitions(&source),
        Ok(())
    );
}

#[test]
fn interrupt_return_validator_rejects_a_locking_saved_frame_lookup() {
    let source = repo_text("kernel/src/interrupts/context_switch.rs");
    let mutant = mutate_function(
        &source,
        "saved_context_is_kernel_frame",
        "thread.privilege == ThreadPrivilege::User && is_kernel_code_selector(thread.context.cs)",
        "scheduler::with_thread_mut(thread.id, |row| row.privilege == ThreadPrivilege::User && is_kernel_code_selector(row.context.cs)).unwrap_or(false)",
    );
    assert_eq!(
        validate_interrupt_return_scheduler_acquisitions(&mutant),
        Err("saved-frame helper takes a lock of its own".to_string())
    );
    let mutant = mutate_function(
        &source,
        "switch_to_thread",
        "    // Switch TLS if needed (kernel threads don't have TLS)\n",
        "    let _again = scheduler::with_thread_mut(thread_id, |thread| thread.has_started);\n    // Switch TLS if needed (kernel threads don't have TLS)\n",
    );
    assert!(validate_interrupt_return_scheduler_acquisitions(&mutant).is_err());
}

#[test]
fn abort_dispatch_rollback_preserves_resume_thread_state() {
    let source = repo_text("kernel/src/task/scheduler.rs");
    assert_eq!(
        validate_abort_dispatch_preserves_resume_state(&source),
        Ok(())
    );
}

#[test]
fn abort_dispatch_validator_rejects_unconditional_running_transition() {
    let synthetic = r#"
        fn abort_dispatch_and_resume(resume_thread_id: u64) {
            let (resume_runnable, thread_ptr) = match sched.get_thread_mut(resume_thread_id) {
                Some(thread) => {
                    let resume_runnable = matches!(
                        thread.state,
                        ThreadState::Ready | ThreadState::Running
                    );
                    thread.set_running();
                    (resume_runnable, thread as *mut Thread)
                }
                None => return,
            };
            if resume_runnable {
                for queue in sched.per_cpu_queues.iter_mut() {
                    if let Some(position) =
                        queue.iter().position(|&id| id == resume_thread_id)
                    {
                        queue.remove(position);
                    }
                }
            }
        }
    "#;
    assert!(validate_abort_dispatch_preserves_resume_state(synthetic).is_err());
}

#[test]
fn abort_dispatch_validator_rejects_unguarded_resume_dequeue() {
    let synthetic = r#"
        fn abort_dispatch_and_resume(resume_thread_id: u64) {
            let (resume_runnable, thread_ptr) = match sched.get_thread_mut(resume_thread_id) {
                Some(thread) => {
                    let resume_runnable = matches!(
                        thread.state,
                        ThreadState::Ready | ThreadState::Running
                    );
                    if resume_runnable {
                        thread.set_running();
                    }
                    (resume_runnable, thread as *mut Thread)
                }
                None => return,
            };
            for queue in sched.per_cpu_queues.iter_mut() {
                if let Some(position) = queue.iter().position(|&id| id == resume_thread_id) {
                    queue.remove(position);
                }
            }
        }
    "#;
    assert!(validate_abort_dispatch_preserves_resume_state(synthetic).is_err());
}

#[test]
fn terminated_signal_dispatch_completes_switch_to_idle() {
    let source = repo_text("kernel/src/signal/user_work.rs");
    assert_eq!(
        validate_terminated_signal_dispatch_switches_to_idle(&source),
        Ok(())
    );
}

#[test]
fn terminated_signal_validator_rejects_bookkeeping_rollback() {
    let synthetic = r#"
        fn deliver_x86(thread_id: u64, resume_thread_id: u64) {
            match signal_result {
                SignalDeliveryResult::Terminated(notification) => {
                    scheduler::abort_dispatch_and_resume(thread_id, resume_thread_id);
                    delivery::abandon_syscall_return();
                }
                SignalDeliveryResult::NoAction => {}
            }
        }
    "#;
    assert!(validate_terminated_signal_dispatch_switches_to_idle(synthetic).is_err());
}

#[test]
fn terminated_signal_validator_rejects_return_without_completed_switch() {
    let synthetic = r#"
        fn deliver_x86() {
            match signal_result {
                SignalDeliveryResult::Terminated(notification) => {
                    delivery::notify_parent_of_termination_deferred(&notification);
                    return;
                    delivery::abandon_syscall_return();
                }
                SignalDeliveryResult::NoAction => {}
            }
        }
    "#;
    assert!(validate_terminated_signal_dispatch_switches_to_idle(synthetic).is_err());
}

#[test]
fn every_save_failure_rolls_back_the_committed_dispatch() {
    let source = repo_text("kernel/src/interrupts/context_switch.rs");
    assert_eq!(validate_save_failure_rollback(&source), Ok(()));
}

#[test]
fn save_failure_rollback_validator_rejects_unpaired_return() {
    let synthetic = r#"
        fn check_need_resched_and_switch() {
            let (blocked_in_syscall, old_thread_is_user, old_thread_terminated) = current_thread_fields();
            if from_userspace {
                if save_failed {
                    return;
                }
            }
            switch_to_thread(new_thread_id);
        }
    "#;
    assert!(validate_save_failure_rollback(synthetic).is_err());
}

#[test]
fn save_failure_rollback_validator_rejects_rollback_after_return() {
    let synthetic = r#"
        fn check_need_resched_and_switch() {
            let (blocked_in_syscall, old_thread_is_user, old_thread_terminated) = current_thread_fields();
            if from_userspace {
                if save_failed {
                    return;
                    scheduler::abort_dispatch_and_resume(new_thread_id, old_thread_id);
                }
            }
            switch_to_thread(new_thread_id);
        }
    "#;
    assert!(validate_save_failure_rollback(synthetic).is_err());
}

#[test]
fn every_switch_return_rolls_back_the_committed_dispatch() {
    let source = repo_text("kernel/src/interrupts/context_switch.rs");
    assert_eq!(validate_switch_dispatch_rollback(&source), Ok(()));
}

#[test]
fn switch_dispatch_rollback_validator_rejects_unpaired_return() {
    let synthetic = r#"
        fn switch_to_thread() {
            per_cpu::set_current_thread(incoming);
            return;
        }
    "#;
    assert!(validate_switch_dispatch_rollback(synthetic).is_err());
}

#[test]
fn switch_dispatch_rollback_validator_rejects_rollback_after_return() {
    let synthetic = r#"
        fn switch_to_thread() {
            per_cpu::set_current_thread(incoming);
            return;
            scheduler::abort_dispatch_and_resume(thread_id, resume_thread_id);
        }
    "#;
    assert!(validate_switch_dispatch_rollback(synthetic).is_err());
}

#[test]
fn rollback_return_alternation_rejects_return_without_commitment() {
    assert!(validate_rollback_return_alternation("return;", "synthetic region").is_err());
}

const FATAL_EXCEPTION_PATH: &str = "kernel/src/arch_impl/aarch64/exception.rs";
const SCHEDULER_PATH: &str = "kernel/src/task/scheduler.rs";

#[derive(Clone, Debug)]
struct SourceFunction {
    name: String,
    name_offset: usize,
    open: usize,
    close: usize,
    is_public: bool,
    is_extern_entry: bool,
}

#[derive(Clone, Copy, Debug)]
struct LexicalBlock {
    open: usize,
    close: usize,
    el0_guarded: bool,
}

fn compact_code(fragment: &str) -> String {
    normalized_code(fragment)
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect()
}

fn header_is_positive_el0_guard(header: &str) -> bool {
    let compact = compact_code(header);
    let Some(condition) = compact.strip_prefix("if") else {
        return false;
    };
    if condition.contains("||")
        || condition.contains("from_el0==false")
        || condition.contains("false==from_el0")
        || condition.contains("from_el0!=true")
        || condition.contains("true!=from_el0")
    {
        return false;
    }

    let condition_mask = code_mask(condition);
    identifier_offsets(condition, &condition_mask, "from_el0")
        .into_iter()
        .any(|offset| {
            let bytes = condition.as_bytes();
            let mut cursor = offset;
            while cursor > 0 && bytes[cursor - 1] == b'(' {
                cursor -= 1;
            }
            cursor == 0 || bytes[cursor - 1] != b'!'
        })
}

fn lexical_blocks(source: &str, mask: &[bool]) -> Vec<LexicalBlock> {
    let bytes = source.as_bytes();
    let mut blocks = Vec::new();
    let mut stack = Vec::new();
    let mut header_start = 0usize;

    for index in 0..bytes.len() {
        if !mask[index] {
            continue;
        }
        match bytes[index] {
            b'{' => {
                let el0_guarded = header_is_positive_el0_guard(&source[header_start..index]);
                stack.push((index, el0_guarded));
                header_start = index + 1;
            }
            b'}' => {
                if let Some((open, el0_guarded)) = stack.pop() {
                    blocks.push(LexicalBlock {
                        open,
                        close: index,
                        el0_guarded,
                    });
                }
                header_start = index + 1;
            }
            b';' => header_start = index + 1,
            _ => {}
        }
    }
    blocks
}

fn source_functions(source: &str, mask: &[bool], blocks: &[LexicalBlock]) -> Vec<SourceFunction> {
    let bytes = source.as_bytes();
    let mut functions = Vec::new();
    let x86_items: Vec<_> = item_spans(source, mask).into_iter()
        .filter(|(_, _, item)| item.starts_with("#[cfg(target_arch=x86_64)]")
            || item.starts_with("#[cfg(all(target_arch=x86_64,"))
        .collect();


    for fn_offset in identifier_offsets(source, mask, "fn") {
        let mut cursor = fn_offset + "fn".len();
        while cursor < bytes.len() && (!mask[cursor] || bytes[cursor].is_ascii_whitespace()) {
            cursor += 1;
        }
        let name_offset = cursor;
        while cursor < bytes.len() && mask[cursor] && identifier_byte(bytes[cursor]) {
            cursor += 1;
        }
        if cursor == name_offset {
            continue;
        }
        let Some((_, open)) = definition_span(source, mask, name_offset, cursor) else {
            continue;
        };
        let Some(block) = blocks.iter().find(|block| block.open == open) else {
            continue;
        };
        // An x86-only module can contain a method named like an ARM64
        // callee. Exclude its definitions from the ARM64 call graph.
        if x86_items.iter().any(|(start, end, _)| *start <= open && block.close <= *end) {
            continue;
        }
        let header_start = (0..fn_offset)
            .rev()
            .find(|index| mask[*index] && matches!(bytes[*index], b';' | b'{' | b'}'))
            .map_or(0, |delimiter| delimiter + 1);
        let header = &source[header_start..open];
        let header_mask = code_mask(header);
        let relative_fn = fn_offset - header_start;
        let is_public = identifier_offsets(header, &header_mask, "pub")
            .into_iter()
            .any(|offset| offset < relative_fn);
        let is_extern_entry = is_public
            && identifier_offsets(header, &header_mask, "extern")
                .into_iter()
                .any(|offset| offset < relative_fn);

        functions.push(SourceFunction {
            name: source[name_offset..cursor].to_owned(),
            name_offset,
            open,
            close: block.close,
            is_public,
            is_extern_entry,
        });
    }
    functions
}

struct FatalSourceAnalysis {
    mask: Arc<Vec<bool>>,
    blocks: Vec<LexicalBlock>,
    functions: Vec<SourceFunction>,
    definition_names: BTreeSet<usize>,
    module_names: BTreeSet<String>,
    calls: Mutex<BTreeMap<String, Arc<Vec<usize>>>>,
}

fn fatal_source_analysis(source: &str) -> Arc<FatalSourceAnalysis> {
    static SOURCES: SourceCache<FatalSourceAnalysis> = OnceLock::new();
    cached_source(&SOURCES, source, || {
        let mask = code_mask(source);
        let blocks = lexical_blocks(source, &mask);
        let functions = source_functions(source, &mask, &blocks);
        let definition_names = functions
            .iter()
            .map(|function| function.name_offset)
            .collect();
        let module_names = module_function_bodies(source).into_keys().collect();
        FatalSourceAnalysis {
            mask,
            blocks,
            functions,
            definition_names,
            module_names,
            calls: Mutex::default(),
        }
    })
}

impl FatalSourceAnalysis {
    fn call_offsets(&self, source: &str, name: &str) -> Arc<Vec<usize>> {
        if let Some(calls) = self.calls.lock().unwrap().get(name).cloned() {
            return calls;
        }
        // Keep the original matcher, including its byte boundaries and
        // treatment of comments, strings and compiled-out mutation legs.
        let calls = Arc::new(call_offsets(source, &self.mask, name));
        debug_assert!(calls.windows(2).all(|pair| pair[0] < pair[1]));
        Arc::clone(self.calls.lock().unwrap().entry(name.to_owned()).or_insert(calls))
    }
}

fn derived_blocking_scheduler_accessors(
    scheduler_source: &str,
) -> Result<BTreeSet<String>, String> {
    let analysis = fatal_source_analysis(scheduler_source);
    let bodies = module_function_bodies(scheduler_source);
    let mut helpers = BTreeSet::new();

    if bodies.contains_key("lock_scheduler") {
        helpers.insert("lock_scheduler".to_string());
    }
    // Follow private acquisition helpers to a fixed point, including cfg-split
    // bodies. Public accessor calls are checked by the fatal-callee census;
    // they do not turn their callers into acquisition helpers themselves.
    loop {
        let mut callers = BTreeSet::new();
        for function in analysis.functions.iter().filter(|function| !function.is_public) {
            if helpers.contains(&function.name) {
                continue;
            }
            if bodies.get(&function.name).is_some_and(|definitions| {
                definitions.iter().any(|body| {
                    let body_mask = code_mask(body);
                    helpers.iter().any(|callee| {
                        !call_offsets(body, &body_mask, callee).is_empty()
                    })
                })
            }) {
                callers.insert(function.name.clone());
            }
        }
        if callers.is_empty() {
            break;
        }
        helpers.extend(callers);
    }
    let mut blocking = helpers.clone();
    for function in analysis.functions.iter().filter(|function| function.is_public) {
        if bodies.get(&function.name).is_some_and(|definitions| {
            definitions.iter().any(|body| {
                let body_mask = code_mask(body);
                helpers.iter().any(|helper| {
                    !call_offsets(body, &body_mask, helper).is_empty()
                })
            })
        }) {
            blocking.insert(function.name.clone());
        }
    }

    if blocking.is_empty() {
        return Err("blocking scheduler accessor derivation is empty".to_string());
    }
    let missing: Vec<_> = ["current_thread_id", "with_scheduler", "with_thread_mut"]
        .into_iter()
        .filter(|anchor| !blocking.contains(*anchor))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "blocking scheduler accessor derivation missing anchors: {}",
            missing.join(", ")
        ));
    }
    if blocking.contains("try_dump_state") {
        return Err("try_dump_state was misclassified as blocking".to_string());
    }
    Ok(blocking)
}

#[test]
fn blocking_scheduler_accessors_follow_private_lock_helpers() {
    let source = r#"
        fn lock_scheduler() {}
        fn with_scheduler_lock() {
            without_interrupts(|| {
                let guard = lock_scheduler();
                f(guard)
            })
        }
        fn outer_helper() { with_scheduler_lock(); }
        pub fn current_thread_id() { lock_scheduler(); }
        pub fn with_scheduler() { with_scheduler_lock(); }
        pub fn with_thread_mut() { outer_helper(); }
        pub fn try_dump_state() {
            // with_scheduler_lock();
            let diagnostic = "lock_scheduler()";
            try_lock_scheduler();
        }
    "#;
    assert_eq!(
        derived_blocking_scheduler_accessors(source),
        Ok(BTreeSet::from([
            "lock_scheduler".to_owned(),
            "with_scheduler_lock".to_owned(),
            "outer_helper".to_owned(),
            "current_thread_id".to_owned(),
            "with_scheduler".to_owned(),
            "with_thread_mut".to_owned(),
        ]))
    );
    let disconnected = source.replace("lock_scheduler();", "try_lock_scheduler();");
    assert_eq!(
        derived_blocking_scheduler_accessors(&disconnected),
        Err("blocking scheduler accessor derivation missing anchors: current_thread_id, with_scheduler, with_thread_mut".to_owned())
    );
}

fn call_is_el0_guarded(blocks: &[LexicalBlock], offset: usize) -> bool {
    blocks
        .iter()
        .any(|block| block.el0_guarded && block.open < offset && offset < block.close)
}

fn enclosing_function<'a>(
    functions: &'a [SourceFunction],
    offset: usize,
) -> Option<&'a SourceFunction> {
    functions
        .iter()
        .filter(|function| function.open < offset && offset < function.close)
        .max_by_key(|function| function.open)
}

fn el0_only_functions(
    exception_source: &str,
    mask: &[bool],
    blocks: &[LexicalBlock],
    functions: &[SourceFunction],
) -> BTreeSet<String> {
    let names: BTreeSet<_> = functions
        .iter()
        .map(|function| function.name.clone())
        .collect();
    let definition_names: BTreeSet<_> = functions
        .iter()
        .map(|function| function.name_offset)
        .collect();
    let entry_points: BTreeSet<_> = functions
        .iter()
        .filter(|function| function.is_extern_entry)
        .map(|function| function.name.clone())
        .collect();
    let call_sites: BTreeMap<_, _> = names
        .iter()
        .map(|name| {
            let calls = call_offsets(exception_source, mask, name)
                .into_iter()
                .filter(|offset| !definition_names.contains(offset))
                .collect::<Vec<_>>();
            (name.clone(), calls)
        })
        .collect();

    let mut el0_only = BTreeSet::new();
    loop {
        let newly_el0_only: Vec<_> = call_sites
            .iter()
            .filter(|(name, calls)| {
                !entry_points.contains(*name)
                    && !calls.is_empty()
                    && calls.iter().all(|offset| {
                        call_is_el0_guarded(blocks, *offset)
                            || enclosing_function(functions, *offset)
                                .is_some_and(|caller| el0_only.contains(&caller.name))
                    })
            })
            .map(|(name, _)| name.clone())
            .filter(|name| !el0_only.contains(name))
            .collect();
        if newly_el0_only.is_empty() {
            break;
        }
        el0_only.extend(newly_el0_only);
    }
    el0_only
}

fn blocking_calls(
    source: &str,
    mask: &[bool],
    blocking: &BTreeSet<String>,
) -> Vec<(usize, String)> {
    let mut calls = Vec::new();
    for accessor in blocking {
        calls.extend(
            call_offsets(source, mask, accessor)
                .into_iter()
                .map(|offset| (offset, accessor.clone())),
        );
    }
    calls.sort_unstable();
    calls
}

fn scanned_fatal_sources(
    exception_source: &str,
    scheduler_source: &str,
    aarch64_sources: &[(String, String)],
) -> Vec<(String, String)> {
    let mut sources: Vec<_> = aarch64_sources
        .iter()
        .filter(|(path, _)| path != FATAL_EXCEPTION_PATH && path != SCHEDULER_PATH)
        .cloned()
        .collect();
    sources.push((FATAL_EXCEPTION_PATH.to_owned(), exception_source.to_owned()));
    sources.push((SCHEDULER_PATH.to_owned(), scheduler_source.to_owned()));
    sources.sort_by(|left, right| left.0.cmp(&right.0));
    sources
}

fn resolved_callees_in_range(
    call_sites: &BTreeMap<String, Arc<Vec<usize>>>,
    definition_names: &BTreeSet<usize>,
    open: usize,
    close: usize,
) -> BTreeSet<String> {
    call_sites
        .iter()
        .filter(|(_, calls)| {
            // match_indices produces sorted offsets. Restrict the cached
            // results to the exact open interval the original scan checked.
            let start = calls.partition_point(|offset| *offset <= open);
            calls[start..]
                .iter()
                .take_while(|offset| **offset < close)
                .any(|offset| !definition_names.contains(offset))
        })
        .map(|(name, _)| name.clone())
        .collect()
}

fn derived_fatal_callees(
    exception_source: &str,
    exception_blocks: &[LexicalBlock],
    exception_functions: &[SourceFunction],
    el0_only: &BTreeSet<String>,
    scanned_sources: &[(String, String)],
) -> Result<BTreeSet<String>, String> {
    let resolved_names: BTreeSet<_> = scanned_sources
        .iter()
        .flat_map(|(_, source)| {
            fatal_source_analysis(source)
                .module_names
                .iter()
                .cloned()
                .collect::<Vec<_>>()
        })
        .collect();
    let exception_definition_names: BTreeSet<_> = exception_functions
        .iter()
        .map(|function| function.name_offset)
        .collect();
    let exception_analysis = fatal_source_analysis(exception_source);

    // Seeds are derived from every resolved call site that the existing
    // exception-region analysis says an EL1 exception can reach.
    let mut fatal_callees: BTreeSet<_> = resolved_names
        .iter()
        .filter(|name| {
            exception_analysis
                .call_offsets(exception_source, name)
                .iter()
                .copied()
                .filter(|offset| !exception_definition_names.contains(offset))
                .any(|offset| {
                    !call_is_el0_guarded(exception_blocks, offset)
                        && !enclosing_function(exception_functions, offset)
                            .is_some_and(|function| el0_only.contains(&function.name))
                })
        })
        .cloned()
        .collect();

    // Build each definition's outgoing edges once, using the same source-wide
    // call matcher and definition exclusion as the original closure loop.
    // Union same-named definitions, including definitions in different files.
    let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (_, source) in scanned_sources {
        let analysis = fatal_source_analysis(source);
        let call_sites = resolved_names
            .iter()
            .map(|name| (name.clone(), analysis.call_offsets(source, name)))
            .collect();
        for function in &analysis.functions {
            edges
                .entry(function.name.clone())
                .or_default()
                .extend(resolved_callees_in_range(
                    &call_sites,
                    &analysis.definition_names,
                    function.open,
                    function.close,
                ));
        }
    }

    // Follow only callees whose definitions are inside the bounded source
    // domain. This is deliberately a downward closure: callers of a fatal
    // emitter do not become fatal merely because they can invoke it.
    loop {
        let mut newly_reached = BTreeSet::new();
        for name in &fatal_callees {
            if let Some(callees) = edges.get(name) {
                newly_reached.extend(callees.iter().cloned());
            }
        }
        newly_reached.retain(|name| !fatal_callees.contains(name));
        if newly_reached.is_empty() {
            break;
        }
        fatal_callees.extend(newly_reached);
    }

    if fatal_callees.is_empty() {
        return Err("fatal-callee derivation is empty".to_string());
    }
    let missing: Vec<_> = [
        "dump_el1_fatal_frame_and_dispatch_trace",
        "dump_all_save_skew_snapshots",
        "dump_dispatch_trace",
        "dump_cpu_state_history_postmortem",
    ]
    .into_iter()
    .filter(|anchor| !fatal_callees.contains(*anchor))
    .collect();
    if !missing.is_empty() {
        return Err(format!(
            "fatal-callee derivation missing anchors: {}",
            missing.join(", ")
        ));
    }

    // Neither ordinary function is reachable in the callee direction from an
    // EL1-reachable fatal region: one is a syscall, the other a thread-context
    // placement diagnostic. This precision assertion is not an allowlist.
    let unexpected: Vec<_> = ["sys_fork_aarch64", "dump_thread_placement"]
        .into_iter()
        .filter(|name| fatal_callees.contains(*name))
        .collect();
    if !unexpected.is_empty() {
        return Err(format!(
            "fatal-callee derivation reached ordinary functions: {}",
            unexpected.join(", ")
        ));
    }

    Ok(fatal_callees)
}

fn validate_fatal_scheduler_accessor_census(
    exception_source: &str,
    scheduler_source: &str,
    aarch64_sources: &[(String, String)],
) -> Result<(), String> {
    let blocking = derived_blocking_scheduler_accessors(scheduler_source)?;
    let exception_sources = vec![(FATAL_EXCEPTION_PATH.to_owned(), exception_source.to_owned())];
    let total_blocking_calls = census(&exception_sources, |source, mask| {
        blocking_calls(source, mask, &blocking)
            .into_iter()
            .map(|(offset, _)| offset)
            .collect()
    })
    .values()
    .sum::<usize>();
    if total_blocking_calls == 0 {
        return Err("exception.rs blocking-accessor call-site census is empty".to_string());
    }

    let exception_analysis = fatal_source_analysis(exception_source);
    let exception_mask = &exception_analysis.mask;
    let exception_blocks = &exception_analysis.blocks;
    let exception_functions = &exception_analysis.functions;
    let el0_only = el0_only_functions(
        exception_source,
        exception_mask,
        exception_blocks,
        exception_functions,
    );
    let mut violations = census_tagged(&exception_sources, |source, mask| {
        blocking_calls(source, mask, &blocking)
            .into_iter()
            .filter(|(offset, _)| {
                !call_is_el0_guarded(exception_blocks, *offset)
                    && !enclosing_function(exception_functions, *offset)
                        .is_some_and(|function| el0_only.contains(&function.name))
            })
            .collect()
    });

    let scanned_sources =
        scanned_fatal_sources(exception_source, scheduler_source, aarch64_sources);
    let fatal_callees = derived_fatal_callees(
        exception_source,
        exception_blocks,
        exception_functions,
        &el0_only,
        &scanned_sources,
    )?;
    let external_sources: Vec<_> = scanned_sources
        .iter()
        .filter(|(path, _)| path != FATAL_EXCEPTION_PATH)
        .cloned()
        .collect();
    let external_violations = census_tagged(&external_sources, |source, _| {
        let analysis = fatal_source_analysis(source);
        let mut calls = BTreeSet::new();
        for function in analysis
            .functions
            .iter()
            .filter(|function| fatal_callees.contains(&function.name))
        {
            let body = &source[function.open..=function.close];
            let body_mask = code_mask(body);
            for (offset, accessor) in blocking_calls(body, &body_mask, &blocking) {
                calls.insert((function.open + offset, accessor));
            }
        }
        calls.into_iter().collect()
    });
    violations.extend(external_violations);

    census_error(&violations, &[])
}

fn aarch64_sources_with_exception(exception_source: &str) -> Vec<(String, String)> {
    let root = repo_root();
    let mut sources: Vec<_> = rust_sources_below("kernel/src/arch_impl/aarch64")
        .iter()
        .cloned()
        .map(|(path, source)| {
            let relative = path
                .strip_prefix(&root)
                .expect("AArch64 source below repository root")
                .to_string_lossy()
                .into_owned();
            let source = if relative == FATAL_EXCEPTION_PATH {
                exception_source.to_owned()
            } else {
                source
            };
            (relative, source)
        })
        .collect();
    sources.sort_by(|left, right| left.0.cmp(&right.0));
    sources
}

#[test]
fn fatal_exception_reports_never_take_blocking_scheduler_accessors() {
    let exception_source = repo_text(FATAL_EXCEPTION_PATH);
    let scheduler_source = repo_text(SCHEDULER_PATH);
    let aarch64_sources = aarch64_sources_with_exception(&exception_source);
    assert_eq!(
        validate_fatal_scheduler_accessor_census(
            &exception_source,
            &scheduler_source,
            &aarch64_sources,
        ),
        Ok(())
    );
}

#[test]
fn fatal_scheduler_census_m_a_rejects_blocking_call_at_fixed_site() {
    let exception_source = repo_text(FATAL_EXCEPTION_PATH);
    let scheduler_source = repo_text(SCHEDULER_PATH);
    let marker = exception_source
        .find("[EL1_INLINE_ABORT] tid=")
        .expect("M-A [EL1_INLINE_ABORT] marker");
    let call = exception_source[..marker]
        .rfind("current_thread_lock_free()")
        .expect("M-A fixed-site lock-free call");
    let mask = code_mask(&exception_source);
    let (statement_start, statement_end) =
        statement_bounds(&exception_source, &mask, call).expect("M-A enclosing statement");
    assert!(statement_start <= call && call < statement_end);

    let mut mutant = exception_source.clone();
    mutant.replace_range(
        call..call + "current_thread_lock_free()".len(),
        "crate::task::scheduler::current_thread_id()",
    );
    assert_ne!(
        mutant, exception_source,
        "M-A fixed [EL1_INLINE_ABORT] lock-free lookup mutation anchor"
    );
    let aarch64_sources = aarch64_sources_with_exception(&mutant);
    assert_eq!(
        validate_fatal_scheduler_accessor_census(&mutant, &scheduler_source, &aarch64_sources),
        Err("+ kernel/src/arch_impl/aarch64/exception.rs :: fn handle_sync_exception => current_thread_id  (1 occurrences, expected none)\n+ kernel/src/task/scheduler.rs :: fn current_thread_id => with_scheduler_lock  (1 occurrences, expected none)\n+ kernel/src/task/scheduler.rs :: fn with_scheduler_lock => lock_scheduler  (1 occurrences, expected none)".to_string())
    );
}

#[test]
fn fatal_scheduler_census_m_b_rejects_blocking_call_in_direct_fatal_callee() {
    let exception_source = repo_text(FATAL_EXCEPTION_PATH);
    let scheduler_source = repo_text(SCHEDULER_PATH);
    assert!(
        function_body(&exception_source, "dump_el1_fatal_frame_and_dispatch_trace").is_some(),
        "M-B direct fatal-callee body anchor"
    );
    let mask = code_mask(&exception_source);
    let (_, open) = definition_offsets(
        &exception_source,
        &mask,
        "dump_el1_fatal_frame_and_dispatch_trace",
    )
    .into_iter()
    .next()
    .expect("M-B direct fatal-callee definition anchor");

    let mut mutant = exception_source.clone();
    mutant.insert_str(
        open + 1,
        "\n    let _ = crate::task::scheduler::current_thread_id();",
    );
    assert_ne!(
        mutant, exception_source,
        "M-B direct fatal-callee insertion mutation anchor"
    );
    let aarch64_sources = aarch64_sources_with_exception(&mutant);
    assert_eq!(
        validate_fatal_scheduler_accessor_census(&mutant, &scheduler_source, &aarch64_sources),
        Err("+ kernel/src/arch_impl/aarch64/exception.rs :: fn dump_el1_fatal_frame_and_dispatch_trace => current_thread_id  (1 occurrences, expected none)\n+ kernel/src/task/scheduler.rs :: fn current_thread_id => with_scheduler_lock  (1 occurrences, expected none)\n+ kernel/src/task/scheduler.rs :: fn with_scheduler_lock => lock_scheduler  (1 occurrences, expected none)".to_string())
    );
}

#[test]
fn fatal_scheduler_census_m_c_rejects_broken_blocking_accessor_derivation() {
    let exception_source = repo_text(FATAL_EXCEPTION_PATH);
    let scheduler_source = repo_text(SCHEDULER_PATH);
    let mutant = scheduler_source.replace("lock_scheduler(", "renamed_lock_scheduler(");
    assert_ne!(
        mutant, scheduler_source,
        "M-C lock_scheduler derivation mutation anchor"
    );
    let aarch64_sources = aarch64_sources_with_exception(&exception_source);
    assert_eq!(
        validate_fatal_scheduler_accessor_census(&exception_source, &mutant, &aarch64_sources),
        Err("blocking scheduler accessor derivation is empty".to_string())
    );
}

#[test]
fn fatal_scheduler_census_m_e_rejects_blocking_call_in_transitive_callee() {
    let exception_source = repo_text(FATAL_EXCEPTION_PATH);
    let scheduler_source = repo_text(SCHEDULER_PATH);
    assert!(
        function_body(&scheduler_source, "dump_cpu_state_history_postmortem").is_some(),
        "M-E transitive fatal-callee body anchor"
    );
    let mask = code_mask(&scheduler_source);
    let (_, open) = definition_offsets(
        &scheduler_source,
        &mask,
        "dump_cpu_state_history_postmortem",
    )
    .into_iter()
    .next()
    .expect("M-E transitive fatal-callee definition anchor");

    let mut mutant = scheduler_source.clone();
    mutant.insert_str(
        open + 1,
        "\n    let _ = crate::task::scheduler::current_thread_id();",
    );
    assert_ne!(
        mutant, scheduler_source,
        "M-E transitive fatal-callee insertion mutation anchor"
    );
    let aarch64_sources = aarch64_sources_with_exception(&exception_source);
    assert_eq!(
        validate_fatal_scheduler_accessor_census(&exception_source, &mutant, &aarch64_sources),
        Err("+ kernel/src/task/scheduler.rs :: #[cfg(target_arch=aarch64)] fn dump_cpu_state_history_postmortem => current_thread_id  (1 occurrences, expected none)\n+ kernel/src/task/scheduler.rs :: fn current_thread_id => with_scheduler_lock  (1 occurrences, expected none)\n+ kernel/src/task/scheduler.rs :: fn with_scheduler_lock => lock_scheduler  (1 occurrences, expected none)".to_string())
    );
}

#[test]
fn fatal_scheduler_census_m_f_rejects_broken_fatal_callee_derivation() {
    let exception_source = repo_text(FATAL_EXCEPTION_PATH);
    let scheduler_source = repo_text(SCHEDULER_PATH);
    let mask = code_mask(&exception_source);
    let blocks = lexical_blocks(&exception_source, &mask);
    let functions = source_functions(&exception_source, &mask, &blocks);
    let definition_name = functions
        .iter()
        .find(|function| function.name == "dump_el1_fatal_frame_and_dispatch_trace")
        .map(|function| function.name_offset)
        .expect("M-F fatal-callee definition anchor");
    let mut calls: Vec<_> = call_offsets(
        &exception_source,
        &mask,
        "dump_el1_fatal_frame_and_dispatch_trace",
    )
    .into_iter()
    .filter(|offset| *offset != definition_name)
    .collect();
    assert!(!calls.is_empty(), "M-F fatal-region call anchors");

    let mut mutant = exception_source.clone();
    calls.sort_unstable_by(|left, right| right.cmp(left));
    for offset in calls {
        mutant.replace_range(
            offset..offset + "dump_el1_fatal_frame_and_dispatch_trace".len(),
            "removed_el1_fatal_frame_and_dispatch_trace",
        );
    }
    assert_ne!(
        mutant, exception_source,
        "M-F fatal-callee derivation mutation anchor"
    );
    let aarch64_sources = aarch64_sources_with_exception(&mutant);
    assert_eq!(
        validate_fatal_scheduler_accessor_census(&mutant, &scheduler_source, &aarch64_sources),
        Err(
            "fatal-callee derivation missing anchors: dump_el1_fatal_frame_and_dispatch_trace"
                .to_string()
        )
    );
}

// =============================================================================
// PR-B stage 2 — per-CPU stack custody, tid-0 retirement, masked reclaim drop
//
// Five structural ratchets. Each censuses a shape DERIVED from the code — the
// function that emits the refusal record, the files that name `idle/0`, the
// pure SPSR-mode predicate — rather than a literal list of names or a line
// number, so moving or renaming the subject is free and removing it is not.
// =============================================================================

const PERCPU_PATH: &str = "kernel/src/arch_impl/aarch64/percpu.rs";
const PER_CPU_AARCH64_PATH: &str = "kernel/src/per_cpu_aarch64.rs";
const AARCH64_CONSTANTS_PATH: &str = "kernel/src/arch_impl/aarch64/constants.rs";
const CONTEXT_SWITCH_PATH: &str = "kernel/src/arch_impl/aarch64/context_switch.rs";
const PERCPU_STACK_ALIEN_LITERAL: &str = "[PERCPU_STACK_ALIEN:";

/// The innermost function definition whose body span contains `offset`.
fn innermost_function<'a>(
    functions: &'a [SourceFunction],
    offset: usize,
) -> Option<&'a SourceFunction> {
    functions
        .iter()
        .filter(|function| function.open < offset && offset < function.close)
        .min_by_key(|function| function.close - function.open)
}

/// The balanced `(...)` argument span of the call whose callee name starts at
/// `name_offset`, as `(first byte after `(`, offset of the closing `)`)`.
fn call_argument_span(source: &str, mask: &[bool], name_offset: usize) -> Option<(usize, usize)> {
    let bytes = source.as_bytes();
    let mut cursor = name_offset;
    while cursor < bytes.len() && mask[cursor] && identifier_byte(bytes[cursor]) {
        cursor += 1;
    }
    let open = (cursor..bytes.len()).find(|index| mask[*index] && !bytes[*index].is_ascii_whitespace())?;
    if bytes[open] != b'(' {
        return None;
    }
    let mut depth = 0usize;
    for index in open..bytes.len() {
        if !mask[index] {
            continue;
        }
        match bytes[index] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some((open + 1, index));
                }
            }
            _ => {}
        }
    }
    None
}

/// Offsets at which `offset_name` appears as the FIRST argument of a call to a
/// `percpu_write_*` helper — i.e. a write to that per-CPU field, as opposed to
/// the `percpu_read_*` of the same field.
fn percpu_write_sites(source: &str, mask: &[bool], offset_name: &str) -> Vec<usize> {
    let bytes = source.as_bytes();
    identifier_offsets(source, mask, offset_name)
        .into_iter()
        .filter(|at| {
            let Some(open) = previous_code(source, mask, *at) else {
                return false;
            };
            if bytes[open] != b'(' {
                return false;
            }
            let Some(name_end) = previous_code(source, mask, open) else {
                return false;
            };
            if !identifier_byte(bytes[name_end]) {
                return false;
            }
            let mut start = name_end;
            while start > 0 && mask[start - 1] && identifier_byte(bytes[start - 1]) {
                start -= 1;
            }
            source[start..=name_end].starts_with("percpu_write_")
        })
        .collect()
}

/// RATCHET 1 — every per-CPU stack-top writer consults the ownership check.
///
/// The check is derived from the file, never named here: the record emitter is
/// the function whose body carries the `[PERCPU_STACK_ALIEN:` refusal record,
/// and the ownership checks are that emitter plus every function in the file
/// that calls it directly. A writer is guarded when it calls one of them.
/// Renaming any of them, or splitting the emitter out of the predicate, is
/// free; removing the consultation from a writer is not.
#[test]
fn percpu_stack_top_writers_consult_the_ownership_check() {
    let source = repo_text(PERCPU_PATH);
    let mask = code_mask(&source);
    let blocks = lexical_blocks(&source, &mask);
    let functions = source_functions(&source, &mask, &blocks);

    // Prose about the record (a doc comment on the emission budget, say) is not
    // the record; only an occurrence inside a function body is.
    let mut check_names: BTreeSet<String> = BTreeSet::new();
    for (record_offset, _) in source.match_indices(PERCPU_STACK_ALIEN_LITERAL) {
        if let Some(function) = innermost_function(&functions, record_offset) {
            check_names.insert(function.name.clone());
        }
    }
    assert_eq!(
        check_names.len(),
        1,
        "expected exactly one function in {PERCPU_PATH} to carry the {PERCPU_STACK_ALIEN_LITERAL} \
         record, derived: {check_names:?}"
    );
    let emitter = check_names.iter().next().expect("derived check name").clone();

    // The predicate may sit one hop above the emitter (a custody test that
    // records and answers), so the guard set is the emitter plus its direct
    // callers in this file.
    let mut checks: BTreeSet<String> = BTreeSet::new();
    checks.insert(emitter.clone());
    for function in &functions {
        if function.name == emitter {
            continue;
        }
        let body = &source[function.open..=function.close];
        let body_mask = code_mask(body);
        if !call_offsets(body, &body_mask, &emitter).is_empty() {
            checks.insert(function.name.clone());
        }
    }
    assert!(
        checks.len() > 1,
        "nothing in {PERCPU_PATH} calls the `{emitter}` record emitter; the guard census is          vacuous"
    );

    let mut writers: BTreeSet<String> = BTreeSet::new();
    for offset_name in [
        "PERCPU_KERNEL_STACK_TOP_OFFSET",
        "PERCPU_USER_RSP_SCRATCH_OFFSET",
    ] {
        for site in percpu_write_sites(&source, &mask, offset_name) {
            let function = innermost_function(&functions, site).unwrap_or_else(|| {
                panic!("write of {offset_name} at byte {site} is outside any function")
            });
            writers.insert(function.name.clone());
        }
    }
    assert!(
        !writers.is_empty(),
        "no function in {PERCPU_PATH} writes PERCPU_KERNEL_STACK_TOP_OFFSET or \
         PERCPU_USER_RSP_SCRATCH_OFFSET; the writer census is vacuous"
    );

    let mut unguarded: Vec<String> = Vec::new();
    for writer in &writers {
        if checks.contains(writer) {
            continue;
        }
        let guarded = functions
            .iter()
            .filter(|function| function.name == *writer)
            .any(|function| {
                let body = &source[function.open..=function.close];
                let body_mask = code_mask(body);
                checks
                    .iter()
                    .any(|check| !call_offsets(body, &body_mask, check).is_empty())
            });
        if !guarded {
            unguarded.push(writer.clone());
        }
    }
    assert!(
        unguarded.is_empty(),
        "these {PERCPU_PATH} functions write a per-CPU stack-top field without calling any \
         ownership check in {checks:?}: {unguarded:?} (writers censused: {writers:?})"
    );
}

/// True when `source` assigns the bare literal `0` to a field named `id`.
fn zero_assigned_to_id_field(source: &str, mask: &[bool]) -> Vec<usize> {
    let bytes = source.as_bytes();
    assigned_value_offsets(source, mask, "0")
        .into_iter()
        .filter(|zero| {
            // The value must be exactly `0`, not `0x…`, `0u64` or `0.0`.
            if bytes
                .get(zero + 1)
                .is_some_and(|byte| identifier_byte(*byte) || *byte == b'.')
            {
                return false;
            }
            let Some(equals) = previous_code(source, mask, *zero) else {
                return false;
            };
            let Some(name_end) = previous_code(source, mask, equals) else {
                return false;
            };
            if !identifier_byte(bytes[name_end]) {
                return false;
            }
            let mut start = name_end;
            while start > 0 && mask[start - 1] && identifier_byte(bytes[start - 1]) {
                start -= 1;
            }
            if &source[start..=name_end] != "id" {
                return false;
            }
            // A field, not a local: the name is reached through `.`.
            previous_code(source, mask, start).is_some_and(|before| bytes[before] == b'.')
        })
        .collect()
}

/// RATCHET 2 — no `idle/0` file hands a live thread the id 0.
///
/// The file set is derived from the `idle/0` literal, so the rule follows
/// the boot idle task wherever it is defined.
#[test]
fn idle_files_do_not_assign_thread_id_zero() {
    let mut named_files: Vec<(String, String)> = Vec::new();
    for (path, source) in rust_sources_below("kernel/src") {
        if !source.contains("idle/0") {
            continue;
        }
        let relative = path
            .strip_prefix(repo_root())
            .expect("source below repository root")
            .to_string_lossy()
            .into_owned();
        named_files.push((relative, source.clone()));
    }
    assert!(
        !named_files.is_empty(),
        "no file below kernel/src contains the literal `idle/0`; the file census is vacuous"
    );

    let mut offenders: Vec<String> = Vec::new();
    for (relative, source) in &named_files {
        let mask = code_mask(source);
        for site in zero_assigned_to_id_field(source, &mask) {
            let line = source[..site].bytes().filter(|byte| *byte == b'\n').count() + 1;
            offenders.push(format!("{relative}:{line}"));
        }
    }
    assert!(
        offenders.is_empty(),
        "0 is the no-thread sentinel and must never be assigned to a live thread's id, but these \
         `idle/0` files do it: {offenders:?} (files censused: {:?})",
        named_files
            .iter()
            .map(|(relative, _)| relative.as_str())
            .collect::<Vec<_>>()
    );
}

/// RATCHET 3 — on aarch64 the reclaimed control blocks are freed with
/// interrupts masked, and on no arch are they freed under the scheduler lock.
///
/// The free is delegated to `release_reclaimed_threads`, which is arch-scoped:
/// masking is what the #609 `ARM64_STACK_BITMAP` race requires and is not
/// charged to arches that do not have it. This ratchet pins the aarch64 arm —
/// the one this suite is about — and the harvest's lock discipline.
#[test]
fn reclaim_drops_thread_control_blocks_inside_the_masked_region() {
    let source = repo_text(SCHEDULER_PATH);
    let mask = code_mask(&source);
    let blocks = lexical_blocks(&source, &mask);
    let functions = source_functions(&source, &mask, &blocks);

    let reclaimers: Vec<&SourceFunction> = functions
        .iter()
        .filter(|function| function.name == "reclaim_terminated_threads")
        .filter(|function| {
            let body = &source[function.open..=function.close];
            let body_mask = code_mask(body);
            !call_offsets(body, &body_mask, "without_interrupts").is_empty()
        })
        .collect();
    assert_eq!(
        reclaimers.len(),
        1,
        "expected exactly one `reclaim_terminated_threads` in {SCHEDULER_PATH} that masks \
         interrupts, found {}",
        reclaimers.len()
    );
    let reclaimer = reclaimers[0];
    let body = &source[reclaimer.open..=reclaimer.close];
    let body_mask = code_mask(body);

    // The harvest is masked; the free is handed to the arch-scoped release.
    let masked = call_offsets(body, &body_mask, "without_interrupts");
    assert_eq!(masked.len(), 1, "one masked region expected, found {masked:?}");
    let (_, masked_end) = call_argument_span(body, &body_mask, masked[0])
        .expect("without_interrupts argument span");
    assert!(
        call_offsets(body, &body_mask, "drop").is_empty(),
        "`reclaim_terminated_threads` must delegate the free to `release_reclaimed_threads` \
         rather than dropping the control blocks itself"
    );
    let releases = call_offsets(body, &body_mask, "release_reclaimed_threads");
    assert_eq!(
        releases.len(),
        1,
        "expected exactly one `release_reclaimed_threads(` call, found {releases:?}"
    );
    let release_call = releases[0];
    assert!(
        masked_end < release_call,
        "the release runs inside the harvest's masked region, which would keep the scheduler \
         lock's masked window open across the free (release at {release_call}, harvest ends at \
         {masked_end})"
    );

    let locks = call_offsets(body, &body_mask, "lock_scheduler");
    assert_eq!(
        locks.len(),
        1,
        "one scheduler lock acquisition expected, found {locks:?}"
    );
    let body_blocks = lexical_blocks(body, &body_mask);
    let guard_scope = body_blocks
        .iter()
        .filter(|block| block.open < locks[0] && locks[0] < block.close)
        .min_by_key(|block| block.close - block.open)
        .expect("innermost block holding the scheduler lock guard");
    assert!(
        guard_scope.close < release_call,
        "the reclaimed control blocks are released while the scheduler lock guard is still in \
         scope (guard scope closes at {}, release at {release_call})",
        guard_scope.close
    );

    // The aarch64 arm of the release: one masked region, one drop, drop inside.
    let releasers: Vec<&SourceFunction> = functions
        .iter()
        .filter(|function| function.name == "release_reclaimed_threads")
        .collect();
    assert_eq!(
        releasers.len(),
        2,
        "expected two arch-scoped `release_reclaimed_threads` definitions, found {}",
        releasers.len()
    );
    let masked_releasers: Vec<&&SourceFunction> = releasers
        .iter()
        .filter(|function| {
            let arm = &source[function.open..=function.close];
            let arm_mask = code_mask(arm);
            !call_offsets(arm, &arm_mask, "without_interrupts").is_empty()
        })
        .collect();
    assert_eq!(
        masked_releasers.len(),
        1,
        "exactly one `release_reclaimed_threads` arm must mask interrupts around the free; \
         masking the page-table-walking arm buys nothing and unmasking the aarch64 arm reopens \
         the #609 window"
    );
    let masked_arm = masked_releasers[0];
    assert!(
        source[..masked_arm.open].rfind("#[cfg(target_arch = \"aarch64\")]")
            > source[..masked_arm.open].rfind("#[cfg(not(target_arch = \"aarch64\"))]"),
        "the masked `release_reclaimed_threads` arm is not the aarch64 one"
    );
    let arm = &source[masked_arm.open..=masked_arm.close];
    let arm_mask = code_mask(arm);
    let arm_masked = call_offsets(arm, &arm_mask, "without_interrupts");
    assert_eq!(
        arm_masked.len(),
        1,
        "one masked region expected in the aarch64 release, found {arm_masked:?}"
    );
    let (arm_start, arm_end) = call_argument_span(arm, &arm_mask, arm_masked[0])
        .expect("aarch64 release without_interrupts argument span");
    let arm_drops = call_offsets(arm, &arm_mask, "drop");
    assert_eq!(
        arm_drops.len(),
        1,
        "expected exactly one explicit `drop(` in the aarch64 release, found {arm_drops:?}"
    );
    assert!(
        arm_start < arm_drops[0] && arm_drops[0] < arm_end,
        "the aarch64 release drops the control blocks OUTSIDE the masked region: \
         `free_kernel_stack` would take ARM64_STACK_BITMAP preemptibly, which is link 1 of the \
         #609 chain (drop at {}, masked region [{arm_start}, {arm_end}))",
        arm_drops[0]
    );

    let (arg_start, arg_end) =
        call_argument_span(arm, &arm_mask, arm_drops[0]).expect("drop argument span");
    let dropped = arm[arg_start..arg_end].trim().to_string();
    assert!(
        !dropped.is_empty(),
        "`drop()` in the aarch64 release names nothing"
    );
}

/// Every spelling of the 4-bit SPSR mode-field mask used in this file: the
/// literal, plus any `const` in the file bound to it.
fn mode_mask_spellings(source: &str, mask: &[bool]) -> BTreeSet<String> {
    let bytes = source.as_bytes();
    let mut spellings: BTreeSet<String> = ["0xF", "0xf", "15"]
        .into_iter()
        .map(str::to_string)
        .collect();
    for keyword in identifier_offsets(source, mask, "const") {
        let mut cursor = keyword + "const".len();
        while cursor < bytes.len() && (!mask[cursor] || bytes[cursor].is_ascii_whitespace()) {
            cursor += 1;
        }
        let name_start = cursor;
        while cursor < bytes.len() && mask[cursor] && identifier_byte(bytes[cursor]) {
            cursor += 1;
        }
        if cursor == name_start {
            continue;
        }
        let Some(semicolon) = (cursor..bytes.len()).find(|index| mask[*index] && bytes[*index] == b';')
        else {
            continue;
        };
        let declaration = normalized_code(&source[cursor..semicolon]);
        if ["= 0xF", "= 0xf", "= 15"]
            .into_iter()
            .any(|tail| declaration.ends_with(tail))
        {
            spellings.insert(source[name_start..cursor].to_owned());
        }
    }
    spellings
}

/// The file's pure SPSR-exception-level predicate: the single function whose
/// whole body is one expression masking `spsr` with the mode field.
fn derived_exception_level_predicate(source: &str) -> String {
    let mask = code_mask(source);
    let blocks = lexical_blocks(source, &mask);
    let functions = source_functions(source, &mask, &blocks);
    let spellings = mode_mask_spellings(source, &mask);

    let mut candidates: BTreeSet<String> = BTreeSet::new();
    for function in &functions {
        let body = normalized_code(&source[function.open..=function.close]);
        if body.contains(';') {
            continue;
        }
        if spellings
            .iter()
            .any(|spelling| body.contains(&format!("spsr & {spelling}")))
        {
            candidates.insert(function.name.clone());
        }
    }
    assert_eq!(
        candidates.len(),
        1,
        "expected exactly one pure SPSR exception-level predicate in {CONTEXT_SWITCH_PATH}, \
         derived: {candidates:?} (mode-mask spellings: {spellings:?})"
    );
    candidates.into_iter().next().expect("derived predicate")
}

/// RATCHET 4 — every kernel-stack-top install into the EL0 scratch slot is
/// preceded by the pending-exception-level test.
///
/// `boot.S` reads the slot the FRAME's SPSR selects, so an install that follows
/// only `from_el0` writes a kernel stack pointer where the hardware will not
/// look and leaves the value it does read stale.
#[test]
fn user_rsp_scratch_kernel_stack_installs_follow_the_pending_exception_level() {
    let source = repo_text(CONTEXT_SWITCH_PATH);
    let mask = code_mask(&source);
    let blocks = lexical_blocks(&source, &mask);
    let functions = source_functions(&source, &mask, &blocks);
    let predicate = derived_exception_level_predicate(&source);

    let mut censused = 0usize;
    let mut unguarded: Vec<String> = Vec::new();
    for call in call_offsets(&source, &mask, "set_user_rsp_scratch") {
        let Some(function) = innermost_function(&functions, call) else {
            continue;
        };
        let Some((arg_start, arg_end)) = call_argument_span(&source, &mask, call) else {
            continue;
        };
        let argument = &source[arg_start..arg_end];
        let argument_mask = code_mask(argument);
        let body = &source[function.open..=function.close];
        let body_mask = code_mask(body);

        // The install is kernel-stack-top-valued either directly, or through a
        // binding in the same body whose initialiser is exactly the per-CPU
        // accessor call. Deliberately NOT any binding that merely mentions a
        // stack top: the idle-return paths install the CPU's own idle stack
        // into this slot ON PURPOSE, because their frames ERET to EL1 and
        // boot.S reads this slot for an EL1 return.
        let direct = !identifier_offsets(argument, &argument_mask, "kernel_stack_top").is_empty();
        let indirect = !direct && {
            let name = argument.trim();
            !name.is_empty()
                && name.bytes().all(identifier_byte)
                && binding_offsets(body, &body_mask, name)
                    .into_iter()
                    .any(|binding| {
                        let statement_end = (binding..body.len())
                            .find(|index| body_mask[*index] && body.as_bytes()[*index] == b';')
                            .unwrap_or(body.len());
                        normalized_code(&body[binding..statement_end])
                            .ends_with("kernel_stack_top()")
                    })
        };
        if !direct && !indirect {
            continue;
        }
        censused += 1;

        let relative_call = call - function.open;
        let tested = call_offsets(body, &body_mask, &predicate)
            .into_iter()
            .any(|test| test < relative_call);
        if !tested {
            let line = source[..call].bytes().filter(|byte| *byte == b'\n').count() + 1;
            unguarded.push(format!("{}:{line} in fn {}", CONTEXT_SWITCH_PATH, function.name));
        }
    }

    assert!(
        censused > 0,
        "no `set_user_rsp_scratch` call in {CONTEXT_SWITCH_PATH} installs the per-CPU kernel \
         stack top; the census is vacuous"
    );
    assert!(
        unguarded.is_empty(),
        "these kernel-stack-top installs into the EL0 scratch slot are not preceded by the \
         pending-exception-level predicate `{predicate}`: {unguarded:?} ({censused} installs \
         censused)"
    );
}

/// The single function in `scope` whose body writes `witness`.
fn sole_writer_of(scope_path: &str, source: &str, witness: &str) -> String {
    let mask = code_mask(source);
    let blocks = lexical_blocks(source, &mask);
    let functions = source_functions(source, &mask, &blocks);
    let mut names: BTreeSet<String> = BTreeSet::new();
    for site in identifier_offsets(source, &mask, witness) {
        if let Some(function) = innermost_function(&functions, site) {
            let body = &source[function.open..=function.close];
            let body_mask = code_mask(body);
            if call_offsets(body, &body_mask, "write_volatile").is_empty() {
                continue;
            }
            names.insert(function.name.clone());
        }
    }
    assert_eq!(
        names.len(),
        1,
        "expected exactly one function in {scope_path} to publish `{witness}`, derived: {names:?}"
    );
    names.into_iter().next().expect("derived publisher")
}

/// RATCHET 5 — `init_cpu` publishes both per-CPU stack facts.
///
/// Both publisher names are derived from the code they write, so either can be
/// renamed freely; dropping either call from `init_cpu` is what fails.
#[test]
fn init_cpu_publishes_both_idle_stack_top_and_stack_ownership() {
    let per_cpu = repo_text(PER_CPU_AARCH64_PATH);
    let constants = repo_text(AARCH64_CONSTANTS_PATH);

    let idle_publisher = sole_writer_of(PER_CPU_AARCH64_PATH, &per_cpu, "idle_stack_top");
    let owner_publisher =
        sole_writer_of(AARCH64_CONSTANTS_PATH, &constants, "PERCPU_STACK_OWNER_MAGIC");

    let body = function_body(&per_cpu, "init_cpu")
        .unwrap_or_else(|| panic!("`init_cpu` body not found in {PER_CPU_AARCH64_PATH}"));
    let body_mask = code_mask(body);

    for publisher in [&idle_publisher, &owner_publisher] {
        assert!(
            !call_offsets(body, &body_mask, publisher).is_empty(),
            "`init_cpu` in {PER_CPU_AARCH64_PATH} does not call `{publisher}`; a CPU would run \
             with an unpublished per-CPU stack fact (derived publishers: idle-stack-top \
             `{idle_publisher}`, stack-owner `{owner_publisher}`)"
        );
    }
}


// ── Saved link-register custody (PR-B round 3) ───────────────────────────────
//
// The campaign hardened every ARCHITECTURAL resume PC — the word that reaches
// ELR_EL1 — and left the DEFERRED one, the link register, with no custody at
// all. These pin the repair: one accessor owns every copy into a saved-LR
// slot, its EL1 arm substitutes a named trampoline instead of storing an
// inadmissible word, its EL0 arm never substitutes at all, and the ret-based
// dispatch restores bytes it copied under the scheduler lock rather than
// re-reading a raw pointer into the scheduler's Vec after the guard is gone.

const AARCH64_CONTEXT_PATH: &str = "kernel/src/arch_impl/aarch64/context.rs";
const THREAD_PATH: &str = "kernel/src/task/thread.rs";

/// Every `<lhs>.x30 = <rhs>;` statement in a source, as (offset, statement).
fn saved_lr_assignments(source: &str, mask: &[bool]) -> Vec<(usize, String)> {
    let bytes = source.as_bytes();
    let mut found = Vec::new();
    for offset in code_offsets(source, mask, ".x30") {
        let mut cursor = offset + ".x30".len();
        while cursor < bytes.len() && (!mask[cursor] || bytes[cursor].is_ascii_whitespace()) {
            cursor += 1;
        }
        // An assignment, not a comparison (`==`) and not a read.
        if bytes.get(cursor) != Some(&b'=') || bytes.get(cursor + 1) == Some(&b'=') {
            continue;
        }
        let mut end = cursor;
        while end < bytes.len() && !(mask[end] && bytes[end] == b';') {
            end += 1;
        }
        found.push((offset, normalized_code(&source[cursor + 1..end])));
    }
    found
}

/// Call sites of `name`, excluding its own declarations (`extern "C" { fn .. }`
/// and definitions), which `call_offsets` cannot tell apart from a call.
fn invocation_offsets(source: &str, mask: &[bool], name: &str) -> Vec<usize> {
    call_offsets(source, mask, name)
        .into_iter()
        .filter(|offset| !preceded_by_keyword(source, mask, *offset, "fn"))
        .collect()
}

/// A word may enter a saved link-register slot only through `set_saved_lr`.
///
/// The dangerous shape is a COPY: a word read out of one saved slot and
/// written into another, propagating whatever the first slot held without any
/// hop being able to tell a return address from a tid. Kernel-authored
/// constants (`0`, the idle entry point) are not copies — the kernel chose
/// those values — and are left alone deliberately; what must not exist is a
/// direct `<slot>.x30 = <other>.x30` anywhere in the two aarch64 files that
/// perform the save/restore, because that is precisely the chain the run-3
/// specimen's `0x19` travelled.
#[test]
fn saved_lr_copies_route_through_the_single_accessor() {
    let mut scanned = 0usize;
    let mut direct_copies: Vec<String> = Vec::new();
    let mut accessor_calls = 0usize;

    for path in [CONTEXT_SWITCH_PATH, AARCH64_CONTEXT_PATH] {
        let source = repo_text(path);
        let mask = code_mask(&source);
        accessor_calls += call_offsets(&source, &mask, "set_saved_lr").len();
        for (offset, rhs) in saved_lr_assignments(&source, &mask) {
            scanned += 1;
            if rhs.contains(".x30") {
                direct_copies.push(format!("{path} @{offset}: .x30 = {rhs}"));
            }
        }
    }

    // Anti-vacuity: the scanner must actually see saved-LR assignments, or a
    // rename would make this test pass by finding nothing at all.
    assert!(
        scanned >= 3,
        "the saved-LR assignment scan found only {scanned} statements across \
         {CONTEXT_SWITCH_PATH} and {AARCH64_CONTEXT_PATH}; the scan is vacuous"
    );
    assert!(
        direct_copies.is_empty(),
        "a saved link register is copied without going through `set_saved_lr`: {direct_copies:?}"
    );
    assert!(
        accessor_calls >= 6,
        "expected every saved-LR producer to call `set_saved_lr` (4 dispatch producers + 2 HAL \
         helpers); found {accessor_calls} call(s)"
    );
}

/// The accessor classifies and reports; it never substitutes.
///
/// The repair this round was scoped for would have replaced an inadmissible
/// word with a named trampoline. Production falsified that at every producer:
/// at EL0 the word is user data the kernel must preserve verbatim; at an
/// exception-saved EL1 producer it is a live register a kernel function may be
/// using as a scratch temporary (measured: a kernel heap address archived and
/// restored for tid 29, `0x28` and `0x0b2d05e0` for tid 32); and for the one
/// class where x30 IS architecturally a PC — an inline-saved context — both
/// dispatch paths already refuse it upstream of this copy, which the ratchet
/// below pins.
#[test]
fn set_saved_lr_classifies_and_reports_without_substituting() {
    let source = repo_text(CONTEXT_SWITCH_PATH);
    let body = function_body(&source, "set_saved_lr")
        .unwrap_or_else(|| panic!("`set_saved_lr` body not found in {CONTEXT_SWITCH_PATH}"));
    let normalized = normalized_code(body);

    assert!(
        normalized.contains("census_resume_pc(which.census_index(el), value); *slot = value;"),
        "`set_saved_lr` must census the word and store it verbatim before any classification; \
         found: {normalized}"
    );
    assert_eq!(
        normalized.matches("*slot =").count(),
        1,
        "`set_saved_lr` writes the slot more than once; the accessor must have exactly one \
         store, and it must be the caller's word"
    );
    assert!(
        !normalized.contains("trampoline"),
        "`set_saved_lr` references a substitute; the negative result above says every producer \
         it serves owns its word"
    );
    assert!(
        body.contains("[LR_NONTEXT:site="),
        "`set_saved_lr` does not report an EL1 word that is not a PC"
    );
    for counter in [
        "SAVED_LR_NONTEXT.fetch_add",
        "SAVED_LR_NONTEXT_SITES.fetch_or",
        "SAVED_LR_EL0_KERNEL_ADDR.fetch_add",
    ] {
        assert!(
            normalized.contains(counter),
            "`set_saved_lr` no longer maintains `{counter}`"
        );
    }

    // Nothing in the tree may install a branch target in a saved-LR slot.
    let sources = rust_sources_below("kernel/src/arch_impl/aarch64");
    for (path, source) in sources {
        assert!(
            !source.contains("aarch64_lr_poisoned_trampoline"),
            "{} still carries the poison trampoline; it was removed as unreachable",
            path.display()
        );
    }
}

/// The word that IS architecturally a resume PC is admitted on both dispatch
/// paths, upstream of the saved-LR copy.
///
/// An inline-saved context's x30 is the return address of the
/// `bl aarch64_inline_schedule_switch` by construction, so a non-PC word there
/// is a corruption — and it is the T3-G run-3 specimen's class
/// (`saved_elr == saved_x30 == schedule_from_kernel+0x119c`). Two admissions
/// stand in front of it and nothing exercised either with that shape until leg
/// L; this pins both so neither can be lost quietly.
#[test]
fn an_inline_saved_resume_pc_is_admitted_on_both_dispatch_paths() {
    let source = repo_text(CONTEXT_SWITCH_PATH);

    let take = function_body(&source, "take_inline_ret_dispatch_info").unwrap_or_else(|| {
        panic!("`take_inline_ret_dispatch_info` body not found in {CONTEXT_SWITCH_PATH}")
    });
    let take_normalized = normalized_code(take);
    assert!(
        take_normalized.contains("let resume_pc = thread.context.x30;"),
        "the ret-based dispatch no longer takes its resume PC from the saved link register"
    );
    assert!(
        take_normalized.contains("if !resume_pc_is_dispatchable(resume_pc)"),
        "the ret-based dispatch no longer admits its resume PC"
    );
    assert!(
        take_normalized.contains("RESUME_PC_SOURCE_RET_DISPATCH"),
        "the ret-based dispatch refusal no longer carries its own source id"
    );

    let restore = function_body(&source, "restore_kernel_context_inline").unwrap_or_else(|| {
        panic!("`restore_kernel_context_inline` body not found in {CONTEXT_SWITCH_PATH}")
    });
    let restore_normalized = normalized_code(restore);
    assert!(
        restore_normalized
            .contains("let resume_pc = if thread.saved_by_inline_schedule { thread.context.x30 }"),
        "the EL1 restore no longer derives an inline-saved context's resume PC from x30, so the \
         saved link register of that class would reach a frame unadmitted"
    );
    assert!(
        restore_normalized.contains("RESUME_PC_SOURCE_EL1_RESTORE"),
        "the EL1 restore no longer records its refusal under its own source id"
    );
    assert!(
        restore_normalized.contains("if !elr_valid"),
        "the EL1 restore no longer refuses on its admission result"
    );
}

/// The EL1 admission is exactly three classes, and the set is pinned as a set.
///
/// Widening it (a fourth disjunct) or narrowing it (dropping the user-address
/// class, which refuses the live user link register the syscall entry stub has
/// not archived yet) both redden this.
#[test]
fn saved_lr_admission_is_the_three_named_classes() {
    let source = repo_text(CONTEXT_SWITCH_PATH);
    let body = function_body(&source, "saved_lr_is_admissible").unwrap_or_else(|| {
        panic!("`saved_lr_is_admissible` body not found in {CONTEXT_SWITCH_PATH}")
    });
    let normalized = normalized_code(body);
    let mut classes: Vec<&str> = normalized
        .trim()
        .trim_start_matches('{')
        .trim_end_matches('}')
        .trim()
        .trim_end_matches(';')
        .split("||")
        .map(str::trim)
        .collect();
    classes.sort_unstable();
    assert_eq!(
        classes,
        [
            "resume_pc_is_dispatchable(value)",
            "value & 0x3 == 0 && resume_pc_is_user_dispatchable(value)",
            "value == SAVED_LR_NONE",
        ],
        "the EL1 saved-LR admission is no longer exactly {{kernel text, the no-return sentinel, \
         a plausible user address}}; found: {classes:?}"
    );
}

/// The ret-based dispatch restores a copy taken under the scheduler lock.
///
/// Before this, the admitted word and the restored word were two different
/// reads: `take_inline_ret_dispatch_info` admitted `thread.context.x30` under
/// the lock and returned `&thread.context`, and the assembly re-read that
/// memory after `drop(guard)` — an unguarded raw pointer into the scheduler's
/// `threads` Vec, across a window a growth, an element shift or a row free
/// could move.
#[test]
fn ret_dispatch_restores_a_staged_copy_taken_under_the_scheduler_lock() {
    let source = repo_text(CONTEXT_SWITCH_PATH);
    let mask = code_mask(&source);

    let take = function_body(&source, "take_inline_ret_dispatch_info").unwrap_or_else(|| {
        panic!("`take_inline_ret_dispatch_info` body not found in {CONTEXT_SWITCH_PATH}")
    });
    let take_mask = code_mask(take);
    assert!(
        !call_offsets(take, &take_mask, "stage_ret_dispatch_context").is_empty(),
        "`take_inline_ret_dispatch_info` does not stage the context it hands to the assembly"
    );
    assert!(
        !normalized_code(take).contains("&thread.context as *const CpuContext"),
        "`take_inline_ret_dispatch_info` still hands out a raw pointer into the scheduler's \
         thread row; the admitted word and the restored word are two reads again"
    );

    let stage = function_body(&source, "stage_ret_dispatch_context").unwrap_or_else(|| {
        panic!("`stage_ret_dispatch_context` body not found in {CONTEXT_SWITCH_PATH}")
    });
    let stage_normalized = normalized_code(stage);
    assert!(
        stage_normalized.contains("identity_is_intact()"),
        "`stage_ret_dispatch_context` does not check that the source row still carries a live \
         CpuContext identity word"
    );
    assert!(
        stage_normalized.contains("(*staged).ctx = context.clone();"),
        "`stage_ret_dispatch_context` does not copy the context into the per-CPU staging slot"
    );
    assert!(
        stage_normalized.contains("if staged_x30 != resume_pc"),
        "`stage_ret_dispatch_context` does not compare the staged link register against the \
         admitted resume PC"
    );

    // No dispatch site may dereference the context pointer at all: the whole
    // point is that nothing reads through it outside the assembly restore.
    assert!(
        !normalized_code(&source).contains("(*ctx_ptr)"),
        "a ret-dispatch site dereferences the context pointer in Rust; the value it needs must \
         be read from the live row under the lock instead"
    );

    let calls = invocation_offsets(&source, &mask, "aarch64_resume_kernel_thread");
    assert_eq!(
        calls.len(),
        2,
        "expected exactly two ret-dispatch call sites (the IRQ path and the inline-schedule \
         trampoline); found {}",
        calls.len()
    );
}

/// Both ret-dispatch sites record their own dispatch-trace row.
///
/// `record_dispatch` had two call sites, both on the ERET path, so the ring's
/// newest entry named whatever was ERET-dispatched before a ret dispatch. In
/// the run-3 specimen that entry named idle while `current_tid` read the
/// ret-dispatched thread, and the ring was read as though it named the last
/// dispatch.
#[test]
fn ret_dispatch_sites_record_an_r_path_dispatch_row() {
    let source = repo_text(CONTEXT_SWITCH_PATH);
    let mask = code_mask(&source);

    let ret_calls = invocation_offsets(&source, &mask, "aarch64_resume_kernel_thread");
    // `code_mask` blanks char literals, so the row marker is found in the raw
    // text; `b'R',` occurs nowhere else in this file.
    let r_rows: Vec<usize> = source.match_indices("b'R',").map(|(at, _)| at).collect();
    assert_eq!(
        r_rows.len(),
        ret_calls.len(),
        "expected one 'R' dispatch-trace row per ret-dispatch site; found {} row(s) for {} \
         site(s)",
        r_rows.len(),
        ret_calls.len()
    );

    for call in &ret_calls {
        let preceding = r_rows.iter().filter(|row| *row < call).count();
        let earlier_calls = ret_calls.iter().filter(|other| *other < call).count();
        assert!(
            preceding > earlier_calls,
            "the ret-dispatch site at byte {call} is not preceded by its own 'R' dispatch-trace \
             row"
        );
    }

    let dumper = function_body(&source, "dump_dispatch_trace")
        .unwrap_or_else(|| panic!("`dump_dispatch_trace` body not found in {CONTEXT_SWITCH_PATH}"));
    assert!(
        dumper.contains("line.char(e.path)"),
        "`dump_dispatch_trace` no longer prints the path character, so an 'R' row would be \
         indistinguishable from a 'K' one"
    );
}

/// The shape of a saved context is a compile-time fact, size included.
///
/// Offset asserts pin where a field starts and say nothing about what follows
/// it. The identity word sits after every offset the assembly knows, so only a
/// size assert makes its position a fact — and the identity word is what the
/// ret-dispatch admission uses to refuse a pointer that no longer names a live
/// `CpuContext`.
#[test]
fn saved_context_layout_and_identity_are_compile_time_facts() {
    let source = repo_text(CONTEXT_SWITCH_PATH);
    let normalized = normalized_code(&source);
    for assertion in [
        "core::mem::size_of::<CpuContext>() == 296",
        "core::mem::size_of::<Aarch64ExceptionFrame>() == 264",
        "core::mem::offset_of!(CpuContext, magic) == 288",
    ] {
        assert!(
            normalized.contains(assertion),
            "{CONTEXT_SWITCH_PATH} no longer const-asserts `{assertion}`"
        );
    }

    let thread = repo_text(THREAD_PATH);
    let thread_normalized = normalized_code(&thread);
    assert!(
        thread_normalized.contains("pub const CPU_CONTEXT_MAGIC: u64 ="),
        "{THREAD_PATH} no longer defines the CpuContext identity word"
    );
    assert!(
        thread_normalized.contains("self.magic == CPU_CONTEXT_MAGIC"),
        "{THREAD_PATH} no longer tests the CpuContext identity word"
    );
    let stamps = thread.matches("magic: CPU_CONTEXT_MAGIC").count();
    assert!(
        stamps >= 3,
        "expected every aarch64 CpuContext constructor to stamp the identity word; found \
         {stamps} stamp(s)"
    );
}

// =============================================================================
// PR-B round 4 — the CPU identity a per-CPU stack decision is made with
//
// Round 2 unified the custody PREDICATE between the producer of an idle
// dispatch SP and the setter that installs it. Round 3 still recorded a
// production refusal, because what the two sides did not share was the CPU
// IDENTITY they fed that predicate: `schedule_from_kernel` captured an index
// with interrupts still enabled, a preemption in that window let another CPU
// resume the thread, and the carried index then chose a stack, a state slot and
// a `cpu_state` row belonging to the CPU it used to be on.
//
// These four ratchets pin the repair by SHAPE — the pivots derived from the
// file, the identity acquisitions derived from each function, the constructors
// derived from the type — never by site line or name list. The site line for
// this defect family has already moved once (5497 → 5985).
// =============================================================================

/// Every stack pivot in the aarch64 context switch: an inline-asm `mov sp, …`
/// and every call to the assembly switch, which pivots on its caller's behalf.
///
/// Derived from the source. The extern declaration of the switch is not a
/// pivot, so a `fn`-preceded occurrence is excluded.
fn stack_pivot_sites(source: &str, mask: &[bool]) -> Vec<usize> {
    let mut sites: Vec<usize> = source
        .match_indices("\"mov sp,")
        .map(|(offset, _)| offset)
        .collect();
    sites.extend(
        call_offsets(source, mask, "aarch64_inline_schedule_switch")
            .into_iter()
            .filter(|offset| !preceded_by_keyword(source, mask, *offset, "fn")),
    );
    sites.sort_unstable();
    sites
}

/// Calls to a function, excluding its own definition.
fn call_sites_excluding_definition(source: &str, mask: &[bool], name: &str) -> Vec<usize> {
    call_offsets(source, mask, name)
        .into_iter()
        .filter(|offset| !preceded_by_keyword(source, mask, *offset, "fn"))
        .collect()
}

/// RATCHET — every stack pivot runs on an adjudicated destination.
///
/// A per-CPU word install is guarded; a pivot is not an install. `mov sp, x`
/// runs on `x` whether or not any per-CPU word ever named it, and the scheduler
/// pivot took its destination from a plain index with no custody check at all.
/// The census is the pivots themselves, so a new pivot that skips the
/// adjudication is a count mismatch rather than an omission nobody notices.
#[test]
fn every_aarch64_stack_pivot_runs_on_an_adjudicated_destination() {
    let source = repo_text(CONTEXT_SWITCH_PATH);
    let mask = code_mask(&source);
    let blocks = lexical_blocks(&source, &mask);
    let functions = source_functions(&source, &mask, &blocks);

    let sites = stack_pivot_sites(&source, &mask);
    assert!(
        sites.len() >= 4,
        "the stack-pivot census found {} sites in {CONTEXT_SWITCH_PATH}; it is vacuous",
        sites.len()
    );

    let adjudications = call_sites_excluding_definition(&source, &mask, "pivot_destination");
    assert_eq!(
        adjudications.len(),
        sites.len(),
        "{} stack pivots but {} pivot adjudications in {CONTEXT_SWITCH_PATH}: every pivot must \
         run on the address custody granted, not on the address it preferred",
        sites.len(),
        adjudications.len()
    );

    for site in &sites {
        let function = innermost_function(&functions, *site)
            .unwrap_or_else(|| panic!("stack pivot at byte {site} is outside any function"));
        assert!(
            adjudications
                .iter()
                .any(|call| function.open < *call && *call < *site),
            "the stack pivot at byte {site} in `{}` is not preceded by a pivot adjudication",
            function.name
        );
    }
}

/// Offsets at which a body acquires a CPU identity.
fn identity_acquisitions(body: &str, mask: &[bool]) -> Vec<usize> {
    let mut offsets = call_offsets(body, mask, "cpu_id");
    offsets.extend(code_offsets(body, mask, "CpuId::current"));
    offsets.sort_unstable();
    offsets
}

/// RATCHET — a pivoting function that masks interrupts reads its identity after
/// the mask.
///
/// This is the producing defect itself. Above the mask the thread is
/// preemptible, so the index it reads names the CPU it happened to be on, not
/// the CPU that will spend it; below the mask the two cannot differ. The census
/// is derived — every pivot-bearing function that masks — so the rule follows
/// the code rather than naming `schedule_from_kernel`.
#[test]
fn a_masking_pivot_function_reads_its_identity_after_the_mask() {
    let source = repo_text(CONTEXT_SWITCH_PATH);
    let mask = code_mask(&source);
    let blocks = lexical_blocks(&source, &mask);
    let functions = source_functions(&source, &mask, &blocks);
    let sites = stack_pivot_sites(&source, &mask);

    let mut checked = 0usize;
    for function in &functions {
        if !sites
            .iter()
            .any(|site| function.open < *site && *site < function.close)
        {
            continue;
        }
        let body = &source[function.open..=function.close];
        let body_mask = code_mask(body);
        let Some(mask_call) = call_offsets(body, &body_mask, "disable_interrupts")
            .into_iter()
            .min()
        else {
            // Already masked by its caller — the trampoline runs this way — so
            // there is no mask in this body to be after.
            continue;
        };
        checked += 1;
        let early: Vec<usize> = identity_acquisitions(body, &body_mask)
            .into_iter()
            .filter(|acquisition| *acquisition < mask_call)
            .collect();
        assert!(
            early.is_empty(),
            "`{}` reads a CPU identity at byte offset(s) {early:?}, before it masks interrupts \
             at {mask_call}: an identity read in a preemptible window can name another CPU by \
             the time it is spent on a per-CPU stack",
            function.name
        );
    }
    assert!(
        checked >= 2,
        "only {checked} pivot-bearing masking function(s) censused; the ratchet is vacuous"
    );
}

/// RATCHET — the identity token has no constructor from a carried index.
///
/// The type is the whole point: a `usize` cannot say when it was read, so the
/// per-CPU stack decisions take a value that can only come from a hardware
/// read. Every construction must therefore live beside such a read and use its
/// result. A `CpuId(some_parameter)` anywhere — in this file or any other —
/// re-opens the class this round closed.
#[test]
fn the_cpu_identity_token_is_only_minted_from_a_hardware_read() {
    let source = repo_text(PERCPU_PATH);
    let mask = code_mask(&source);
    let blocks = lexical_blocks(&source, &mask);
    let functions = source_functions(&source, &mask, &blocks);

    let constructions: Vec<usize> = call_offsets(&source, &mask, "CpuId")
        .into_iter()
        .filter(|offset| !preceded_by_keyword(&source, &mask, *offset, "struct"))
        .collect();
    assert!(
        !constructions.is_empty(),
        "no `CpuId` construction found in {PERCPU_PATH}; the ratchet is vacuous"
    );

    for construction in &constructions {
        let function = innermost_function(&functions, *construction).unwrap_or_else(|| {
            panic!("`CpuId` construction at byte {construction} is outside any function")
        });
        let body = &source[function.open..=function.close];
        let body_mask = code_mask(body);
        assert!(
            !call_offsets(body, &body_mask, "cpu_id").is_empty(),
            "`{}` constructs a `CpuId` without reading the hardware identity",
            function.name
        );

        let (start, end) = call_argument_span(&source, &mask, *construction)
            .expect("`CpuId` construction argument span");
        let argument = source[start..end].trim().to_string();
        if argument.contains("cpu_id") {
            continue;
        }
        // A local is admissible only when it was bound from the hardware read
        // in this same body.
        let binding = format!("let {argument} =");
        let bound = body.find(&binding).map(|at| {
            let statement = &body[at..];
            let end = statement.find(';').unwrap_or(statement.len());
            statement[..end].contains("cpu_id")
        });
        assert_eq!(
            bound,
            Some(true),
            "`{}` constructs a `CpuId` from `{argument}`, which is not bound from a hardware \
             identity read in that body",
            function.name
        );
    }

    let percpu_path = repo_root().join(PERCPU_PATH);
    for (path, other) in rust_sources_below("kernel/src") {
        if path == &percpu_path {
            continue;
        }
        let other_mask = code_mask(&other);
        let elsewhere: Vec<usize> = call_offsets(&other, &other_mask, "CpuId")
            .into_iter()
            .filter(|offset| !preceded_by_keyword(&other, &other_mask, *offset, "struct"))
            .collect();
        assert!(
            elsewhere.is_empty(),
            "{} constructs a `CpuId` outside the type's own module at byte(s) {elsewhere:?}",
            path.display()
        );
    }
}

/// RATCHET — the dispatch adjudicates the SP it is about to resume on, and a
/// refused thread goes to the CPU that owns that stack.
///
/// The ready queues work-steal, so a saved kernel SP standing in a per-CPU slot
/// is otherwise resumed by whichever CPU picks the thread up — two CPUs, one
/// stack. The refusal is only half the repair: bouncing the thread onto the
/// declining CPU's own queue would hand it straight back, so the routing is
/// pinned here too, at the destination the enqueue actually indexes.
#[test]
fn the_aarch64_dispatch_refuses_a_foreign_resume_stack_and_routes_it_home() {
    let source = repo_text(CONTEXT_SWITCH_PATH);
    let mask = code_mask(&source);
    let blocks = lexical_blocks(&source, &mask);
    let functions = source_functions(&source, &mask, &blocks);

    let dispatchers: BTreeSet<String> =
        call_sites_excluding_definition(&source, &mask, "restore_kernel_context_inline")
            .into_iter()
            .filter_map(|offset| innermost_function(&functions, offset))
            .map(|function| function.name.clone())
            .collect();
    assert_eq!(
        dispatchers.len(),
        1,
        "expected exactly one kernel-context dispatch function in {CONTEXT_SWITCH_PATH}, \
         derived: {dispatchers:?}"
    );
    let dispatcher = dispatchers.iter().next().expect("dispatcher").clone();
    let function = functions
        .iter()
        .find(|candidate| candidate.name == dispatcher)
        .expect("dispatcher body");
    let body = &source[function.open..=function.close];
    let body_mask = code_mask(body);

    let adjudication = call_offsets(body, &body_mask, "percpu_stack_resume_permitted")
        .into_iter()
        .min()
        .unwrap_or_else(|| {
            panic!("`{dispatcher}` does not adjudicate the stack it is about to resume on")
        });
    assert!(
        !call_offsets(body, &body_mask, "requeue_thread_on_cpu").is_empty(),
        "`{dispatcher}` refuses a foreign resume stack without routing the thread to the CPU \
         that owns it"
    );
    let install = call_offsets(body, &body_mask, "set_current_thread_ptr")
        .into_iter()
        .min()
        .expect("dispatch installs the current-thread pointer");
    assert!(
        adjudication < install,
        "`{dispatcher}` adjudicates the resume stack only after it has begun installing per-CPU \
         state for the dispatch"
    );

    // The routing helper must enqueue on its own destination parameter.
    let scheduler = repo_text(SCHEDULER_PATH);
    let entry = function_body(&scheduler, "requeue_thread_on_cpu")
        .expect("requeue_thread_on_cpu body");
    let entry_mask = code_mask(entry);
    let delegates: BTreeSet<String> = identifier_offsets(entry, &entry_mask, "self")
        .into_iter()
        .filter_map(|offset| {
            let rest = entry.get(offset + "self.".len()..)?;
            if !entry[offset..].starts_with("self.") {
                return None;
            }
            let name: String = rest
                .chars()
                .take_while(|character| identifier_byte(*character as u8))
                .collect();
            (!name.is_empty() && rest[name.len()..].starts_with('(')).then_some(name)
        })
        .collect();
    assert_eq!(
        delegates.len(),
        1,
        "requeue_thread_on_cpu must delegate to exactly one enqueue implementation, derived: \
         {delegates:?}"
    );
    let delegate = delegates.iter().next().expect("delegate").clone();
    let implementation =
        function_body(&scheduler, &delegate).expect("enqueue implementation body");
    let signature_start = scheduler
        .find(&format!("fn {delegate}("))
        .expect("enqueue implementation signature");
    let signature = &scheduler[signature_start..signature_start
        + scheduler[signature_start..]
            .find('{')
            .expect("enqueue implementation signature end")];
    let destination = signature
        .split(&['(', ')'][..])
        .nth(1)
        .expect("enqueue implementation parameter list")
        .split(',')
        .filter_map(|parameter| parameter.split(':').next())
        .map(str::trim)
        .filter(|parameter| !parameter.is_empty() && *parameter != "&mut self")
        .last()
        .expect("enqueue destination parameter")
        .to_string();

    let pushes = implementation.match_indices("push_back").count();
    assert_eq!(
        pushes, 1,
        "the enqueue implementation `{delegate}` must have exactly one enqueue site"
    );
    let push = implementation
        .find("push_back")
        .expect("enqueue implementation push_back");
    let queue_index_start = implementation[..push]
        .rfind("per_cpu_queues[")
        .expect("enqueue indexes the per-CPU queues")
        + "per_cpu_queues[".len();
    let queue_index_end = queue_index_start
        + implementation[queue_index_start..]
            .find(']')
            .expect("enqueue queue index end");
    assert_eq!(
        implementation[queue_index_start..queue_index_end].trim(),
        destination,
        "`{delegate}` must enqueue on its destination parameter `{destination}`, not on a CPU it \
         reads for itself: routing a stack-pinned thread back to the declining CPU hands it \
         straight back"
    );
}

const CUSTODY_HOST_TEST_PATH: &str = "tests/percpu_stack_custody.rs";

/// The `use super::<module> as <alias>;` in `constants.rs` that names a sibling
/// source file, as `(repository-relative module path, alias)`.
///
/// Derived rather than named so renaming the module or the alias is free.
fn custody_module_import() -> (String, String) {
    let source = repo_text(AARCH64_CONSTANTS_PATH);
    let mask = code_mask(&source);
    let directory = AARCH64_CONSTANTS_PATH
        .rsplit_once('/')
        .expect("constants.rs lives in a directory")
        .0;

    let mut imports: Vec<(String, String)> = Vec::new();
    for use_offset in identifier_offsets(&source, &mask, "use") {
        let rest = &source[use_offset..];
        let Some(statement_end) = rest.find(';') else {
            continue;
        };
        let statement = &rest[.."use".len() + statement_end];
        let mut words = statement.split_whitespace().skip(1);
        let Some(path) = words.next() else {
            continue;
        };
        let Some(module) = path.strip_prefix("super::") else {
            continue;
        };
        let module = module.trim_end_matches(';').to_string();
        let alias = match (words.next(), words.next()) {
            (Some("as"), Some(alias)) => alias.trim_end_matches(';').to_string(),
            _ => module.clone(),
        };
        let candidate = format!("{directory}/{module}.rs");
        if repo_root().join(&candidate).is_file() {
            imports.push((candidate, alias));
        }
    }

    assert_eq!(
        imports.len(),
        1,
        "expected {AARCH64_CONSTANTS_PATH} to import exactly one sibling module for the custody \
         arithmetic, derived: {imports:?}"
    );
    imports.pop().expect("custody module import")
}

/// RATCHET — the custody rule the kernel delegates to is the rule a host test
/// EXECUTES.
///
/// Every earlier custody ratchet pins a shape AROUND the predicate; the
/// predicate itself reddened nothing, three reviews running. It does now, but
/// only while two links hold: `constants.rs` must delegate its decisions to the
/// pure module instead of re-inlining them, and the host test must execute
/// every rule that module exports to the kernel. Both links are censuses — the
/// delegated rules are derived from `constants.rs`, not listed here — so adding
/// a rule the host test does not run is a mismatch rather than an omission.
#[test]
fn the_custody_rule_the_kernel_delegates_to_is_executed_by_a_host_test() {
    let (module_path, alias) = custody_module_import();
    let source = repo_text(AARCH64_CONSTANTS_PATH);
    let mask = code_mask(&source);
    let blocks = lexical_blocks(&source, &mask);
    let functions = source_functions(&source, &mask, &blocks);

    // Every `alias::rule(` call in the file: the rules the kernel delegates.
    let mut delegated: BTreeSet<String> = BTreeSet::new();
    let mut delegating_functions: BTreeSet<String> = BTreeSet::new();
    let qualifier = format!("{alias}::");
    for (offset, _) in source.match_indices(&qualifier) {
        if !mask[offset] {
            continue;
        }
        let rest = &source[offset + qualifier.len()..];
        let name: String = rest
            .chars()
            .take_while(|character| identifier_byte(*character as u8))
            .collect();
        if name.is_empty() || !rest[name.len()..].starts_with('(') {
            continue;
        }
        delegated.insert(name);
        if let Some(function) = innermost_function(&functions, offset) {
            delegating_functions.insert(function.name.clone());
        }
    }
    assert!(
        delegated.len() >= 2,
        "{AARCH64_CONSTANTS_PATH} delegates fewer than two custody rules to `{alias}`; the \
         delegation census is vacuous, derived: {delegated:?}"
    );

    // The predicate every custody site funnels through must be one of the
    // delegating functions — re-inlining the rule there orphans the host test.
    assert!(
        delegating_functions.contains("percpu_stack_top_owned_by"),
        "`percpu_stack_top_owned_by` no longer delegates to `{alias}`; the executable custody \
         coverage is orphaned. Delegating functions: {delegating_functions:?}"
    );

    // The host test includes THAT file, not a copy of it.
    let host = repo_text(CUSTODY_HOST_TEST_PATH);
    let path_attribute = host
        .find("#[path = \"")
        .map(|start| start + "#[path = \"".len())
        .expect("the custody host test includes the module by path");
    let path_end = path_attribute
        + host[path_attribute..]
            .find('"')
            .expect("path attribute end quote");
    let included = host[path_attribute..path_end].to_string();
    let normalised = included
        .strip_prefix("../")
        .unwrap_or(&included)
        .to_string();
    assert_eq!(
        normalised, module_path,
        "{CUSTODY_HOST_TEST_PATH} executes `{normalised}` while {AARCH64_CONSTANTS_PATH} \
         delegates to `{module_path}`"
    );

    // And it calls every rule the kernel delegates.
    let host_mask = code_mask(&host);
    let uncovered: Vec<&String> = delegated
        .iter()
        .filter(|rule| call_offsets(&host, &host_mask, rule).is_empty())
        .collect();
    assert!(
        uncovered.is_empty(),
        "{CUSTODY_HOST_TEST_PATH} never executes these custody rules the kernel delegates to \
         `{alias}`: {uncovered:?}"
    );
}

/// RATCHET — a custody decision only reads an ownership record that a sentinel
/// still guards.
///
/// The record sits at the bottom of the idle/exception half, which stacks grow
/// down INTO. Round 4 made that record load-bearing on the dispatch path while
/// it was still the topmost of the reserved words, so a 16-byte overrun could
/// rewrite it with every sentinel reading clean and then answer a custody
/// question with stack bytes. The placement is fixed — the offsets assert their
/// own order and a host test exhausts it — and the trust condition is pinned
/// here: whatever `percpu_stack_top_owned_by` passes as the CLAIM must consult
/// the sentinel constant before it reads the record.
#[test]
fn a_custody_decision_reads_an_ownership_record_only_while_its_sentinel_guards_it() {
    let (_, alias) = custody_module_import();
    let source = repo_text(AARCH64_CONSTANTS_PATH);
    let mask = code_mask(&source);
    let blocks = lexical_blocks(&source, &mask);
    let functions = source_functions(&source, &mask, &blocks);

    let predicate = functions
        .iter()
        .find(|function| function.name == "percpu_stack_top_owned_by")
        .expect("the custody predicate");
    let body = &source[predicate.open..=predicate.close];
    let body_mask = code_mask(body);

    // The claim is the LAST argument of the single delegated call in the body.
    let qualifier = format!("{alias}::");
    let call = body
        .match_indices(&qualifier)
        .find(|(offset, _)| body_mask[*offset])
        .map(|(offset, _)| offset + qualifier.len())
        .expect("the predicate delegates its decision");
    let (span_start, span_end) =
        call_argument_span(body, &body_mask, call).expect("delegated call arguments");
    let mut depth = 0usize;
    let mut last_comma = span_start;
    for (index, byte) in body[span_start..span_end].bytes().enumerate() {
        let at = span_start + index;
        if !body_mask[at] {
            continue;
        }
        match byte {
            b'(' | b'[' | b'<' => depth += 1,
            b')' | b']' | b'>' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => last_comma = at + 1,
            _ => {}
        }
    }
    let claim = body[last_comma..span_end].trim().to_string();
    assert!(
        !claim.is_empty() && claim.chars().all(|character| identifier_byte(character as u8)),
        "the predicate must pass a named claim function, found `{claim}`"
    );

    // Functions in the file that read the sentinel constant, derived.
    let sentinel_readers: BTreeSet<String> = source
        .match_indices("PERCPU_STACK_OVERRUN_SENTINEL")
        .filter(|(offset, _)| mask[*offset])
        .filter_map(|(offset, _)| innermost_function(&functions, offset))
        .map(|function| function.name.clone())
        .collect();
    assert!(
        sentinel_readers.len() >= 2,
        "the overrun sentinel must be written once and read at least once; derived: \
         {sentinel_readers:?}"
    );

    let claim_body = function_body(&source, &claim).expect("claim function body");
    let claim_mask = code_mask(claim_body);
    let consulted: Vec<&String> = sentinel_readers
        .iter()
        .filter(|reader| !call_offsets(claim_body, &claim_mask, reader).is_empty())
        .collect();
    assert!(
        !consulted.is_empty(),
        "`{claim}` hands the ownership record to a custody decision without consulting the \
         sentinel that stands between the record and the stack above it"
    );
}

/// RATCHET — both kernel resume paths adjudicate the stack they resume on.
///
/// There are two, and until this round only one of them asked. The ERET path
/// adjudicates in the dispatcher; the ret path admitted `thread.context.sp`,
/// dereferenced it and made it SP entirely upstream of that dispatcher. The
/// census is the resume ADMISSIONS themselves — the function that restores a
/// kernel context and the function that stages a ret dispatch — so a third
/// resume path is a count mismatch, not a silent omission.
#[test]
fn both_kernel_resume_paths_adjudicate_the_stack_they_resume_on() {
    let source = repo_text(CONTEXT_SWITCH_PATH);
    let mask = code_mask(&source);
    let blocks = lexical_blocks(&source, &mask);
    let functions = source_functions(&source, &mask, &blocks);

    let admission_of = |callee: &str| -> String {
        let owners: BTreeSet<String> = call_sites_excluding_definition(&source, &mask, callee)
            .into_iter()
            .filter_map(|offset| innermost_function(&functions, offset))
            .map(|function| function.name.clone())
            .collect();
        assert_eq!(
            owners.len(),
            1,
            "expected exactly one function in {CONTEXT_SWITCH_PATH} to call `{callee}`, derived: \
             {owners:?}"
        );
        owners.into_iter().next().expect("admission")
    };

    let eret_admission = admission_of("restore_kernel_context_inline");
    let ret_admission = admission_of("stage_ret_dispatch_context");
    assert_ne!(
        eret_admission, ret_admission,
        "the two kernel resume paths must be two admissions"
    );

    let adjudicating: BTreeSet<String> =
        call_offsets(&source, &mask, "percpu_stack_resume_permitted")
            .into_iter()
            .filter_map(|offset| innermost_function(&functions, offset))
            .map(|function| function.name.clone())
            .collect();
    for admission in [&eret_admission, &ret_admission] {
        assert!(
            adjudicating.contains(admission),
            "`{admission}` admits a saved kernel SP without adjudicating whose per-CPU stack it \
             stands in; adjudicating functions: {adjudicating:?}"
        );
    }

    // In the ret admission the adjudication has to come before the SP is spent:
    // the LR slot is read through it, and the staged copy is what the assembly
    // restores SP from.
    let function = functions
        .iter()
        .find(|candidate| candidate.name == ret_admission)
        .expect("ret admission body");
    let body = &source[function.open..=function.close];
    let body_mask = code_mask(body);
    let adjudication = call_offsets(body, &body_mask, "percpu_stack_resume_permitted")
        .into_iter()
        .min()
        .expect("ret admission adjudication");
    let dereference = call_offsets(body, &body_mask, "read_volatile")
        .into_iter()
        .min()
        .expect("the ret admission dereferences the resume SP");
    let staging = call_offsets(body, &body_mask, "stage_ret_dispatch_context")
        .into_iter()
        .min()
        .expect("ret admission staging");
    assert!(
        adjudication < dereference && adjudication < staging,
        "`{ret_admission}` adjudicates the resume stack only after it has dereferenced it or \
         staged the context it will restore"
    );
}

/// RATCHET — work-stealing declines a thread pinned to another CPU's per-CPU
/// stack, and routes it home rather than dropping it.
///
/// Refusing at DISPATCH makes the thread re-selectable, not stack-pinned: the
/// declining CPU steals it straight back off the owner's queue and refuses it
/// again. The census is the steal pops themselves, so a new steal loop that
/// skips the custody query is a count mismatch.
#[test]
fn work_stealing_declines_a_thread_pinned_to_another_cpus_stack() {
    let source = repo_text(SCHEDULER_PATH);
    let mask = code_mask(&source);

    let steals = source
        .match_indices("per_cpu_queues[steal_cpu].pop_front()")
        .filter(|(offset, _)| mask[*offset])
        .count();
    assert!(
        steals >= 2,
        "expected the scheduler to work-steal in more than one place; the steal census is vacuous"
    );

    let declines: Vec<usize> = call_offsets(&source, &mask, "percpu_stack_home_cpu")
        .into_iter()
        .filter(|offset| !preceded_by_keyword(&source, &mask, *offset, "fn"))
        .collect();
    assert_eq!(
        declines.len(),
        steals,
        "every work-steal pop must consult per-CPU stack custody: {steals} steal pops, \
         {} custody queries",
        declines.len()
    );

    for decline in declines {
        let prefix = &source[..decline];
        let binding_start = prefix
            .rfind("Some(")
            .expect("the custody query binds its answer")
            + "Some(".len();
        let binding_end = binding_start
            + source[binding_start..]
                .find(')')
                .expect("custody binding end");
        let binding = source[binding_start..binding_end].trim();
        let window_end = (decline + 400).min(source.len());
        let window = &source[decline..window_end];
        assert!(
            window.contains(&format!("per_cpu_queues[{binding}].push_back")),
            "a work-steal that declines a stack-pinned thread must enqueue it on the CPU that \
             owns the stack (`{binding}`), not drop it or hand it back"
        );
    }
}

/// RATCHET — a refused resume is never routed back to the CPU that declined it.
///
/// The dispatch refuses a foreign resume stack and enqueues the thread on the
/// CPU that owns the slot. When the refusal came from the ownership record
/// rather than from the arithmetic, that owner IS the declining CPU, and the
/// enqueue would hand the thread straight back to the arm that just refused it
/// — a spin that buries its own gate-failing record under repetition. The
/// destination must therefore be filtered against the identity the adjudication
/// was made with, which is what this pins.
#[test]
fn a_refused_resume_is_never_routed_back_to_the_cpu_that_declined_it() {
    let source = repo_text(CONTEXT_SWITCH_PATH);
    let mask = code_mask(&source);
    let blocks = lexical_blocks(&source, &mask);
    let functions = source_functions(&source, &mask, &blocks);

    let dispatchers: BTreeSet<String> =
        call_sites_excluding_definition(&source, &mask, "requeue_thread_on_cpu")
            .into_iter()
            .filter_map(|offset| innermost_function(&functions, offset))
            .map(|function| function.name.clone())
            .collect();
    assert_eq!(
        dispatchers.len(),
        1,
        "expected exactly one function in {CONTEXT_SWITCH_PATH} to route a refused resume, \
         derived: {dispatchers:?}"
    );
    let dispatcher = dispatchers.iter().next().expect("dispatcher").clone();
    let function = functions
        .iter()
        .find(|candidate| candidate.name == dispatcher)
        .expect("dispatcher body");
    let body = &source[function.open..=function.close];
    let body_mask = code_mask(body);

    // The identity the adjudication was made with, derived from its first
    // argument rather than named here.
    let adjudication = call_offsets(body, &body_mask, "percpu_stack_resume_permitted")
        .into_iter()
        .min()
        .expect("the dispatcher adjudicates the resume stack");
    let (span_start, span_end) =
        call_argument_span(body, &body_mask, adjudication).expect("adjudication arguments");
    let identity = body[span_start..span_end]
        .split(',')
        .next()
        .expect("adjudication identity argument")
        .trim()
        .to_string();
    assert!(
        !identity.is_empty()
            && identity
                .chars()
                .all(|character| identifier_byte(character as u8)),
        "the adjudication must take a named identity, found `{identity}`"
    );

    let attribution = call_offsets(body, &body_mask, "percpu_stack_slot_of")
        .into_iter()
        .min()
        .expect("the refusal attributes the SP to a slot");
    let routing = call_offsets(body, &body_mask, "requeue_thread_on_cpu")
        .into_iter()
        .min()
        .expect("the refusal routes the thread");
    assert!(attribution < routing);
    let window = &body[attribution..routing];
    assert!(
        window.contains("filter") && window.contains(&identity),
        "the destination the refusal routes to is not filtered against `{identity}`, the identity \
         that declined the thread: a refusal whose slot is this CPU's own would enqueue the \
         thread on the CPU that just refused it"
    );
}

/// ANTI-VACUITY — the `coreproof_mut_*` exemption cannot hide a real regression.
///
/// `code_mask` masks out the core-proof harness's deliberately-compiled-out
/// mutation legs so that a leg no production build compiles cannot redden a
/// ratchet. An exemption is only safe if it is exactly as narrow as it claims,
/// so this proves both directions on synthetic sources shaped like the two real
/// sites:
///
/// * WITH the positive attribute, the offending construct is invisible;
/// * WITHOUT it, the identical text is visible and the ratchets' own detectors
///   still find it. That is the case where a genuine regression is smuggled in
///   under a mutation-shaped comment, and it must still fire.
///
/// It also checks the production arms in the real files, which are guarded by
/// `#[cfg(not(feature = "coreproof_mut_…"))]`: masking those would silently
/// switch every affected ratchet off.
#[test]
fn the_mutation_leg_exemption_is_exactly_as_narrow_as_it_claims() {
    let gated = concat!(
        "fn pivot() {\n",
        "    #[cfg(feature = \"coreproof_mut_cpu_identity\")]\n",
        "    let premask_cpu = CpuId::current();\n",
        "    disable_interrupts();\n",
        "}\n",
    );
    let ungated = concat!(
        "fn pivot() {\n",
        "    let premask_cpu = CpuId::current();\n",
        "    disable_interrupts();\n",
        "}\n",
    );

    let gated_mask = code_mask(gated);
    assert!(
        identity_acquisitions(gated, &gated_mask).is_empty(),
        "a cfg-gated mutation leg is still visible to the identity census, so the \
         planted defect would redden a ratchet no production build can trip"
    );

    let ungated_mask = code_mask(ungated);
    assert!(
        !identity_acquisitions(ungated, &ungated_mask).is_empty(),
        "an UNGATED identity read before the mask is invisible to the census: the \
         exemption has grown wider than the mutation legs and a real regression \
         could now pass"
    );

    // The same in the other file's shape: a bare `drop(` outside the mask.
    let gated_drop = concat!(
        "fn release(threads: Vec<Box<Thread>>) {\n",
        "    #[cfg(feature = \"coreproof_mut_masked_lock\")]\n",
        "    drop(threads);\n",
        "    #[cfg(not(feature = \"coreproof_mut_masked_lock\"))]\n",
        "    without_interrupts(|| {\n",
        "        drop(threads);\n",
        "    });\n",
        "}\n",
    );
    let gated_drop_mask = code_mask(gated_drop);
    assert_eq!(
        call_offsets(gated_drop, &gated_drop_mask, "drop").len(),
        1,
        "the cfg-gated release leg and the production one are both visible, so the \
         one-drop law counts a construct that never compiles"
    );
    assert_eq!(
        call_offsets(gated_drop, &gated_drop_mask, "without_interrupts").len(),
        1,
        "the production `#[cfg(not(feature = \"coreproof_mut_…\"))]` arm was masked \
         out; that would switch the ratchet off rather than narrow it"
    );

    // And on the real sources: production arms stay visible.
    for path in [CONTEXT_SWITCH_PATH, "kernel/src/task/scheduler.rs"] {
        let source = repo_text(path);
        // `raw_code_mask`, deliberately: `code_mask` has already masked these
        // spans out, so asking it where they are would always answer "nowhere".
        let spans = mutation_leg_mask::mutation_gated_spans(&source, &raw_code_mask(&source));
        assert!(
            !spans.is_empty(),
            "{path} carries no cfg-gated mutation leg, so this file's half of the \
             exemption proves nothing; the register in \
             kernel/src/proof/mutations.rs says it should"
        );
    }
}

#[test]
fn code_mask_raw_string_close_preserves_next_byte() {
    // Check scanner correctness with a consistent live-code token.
    // Hash counts 0, 1, 2, and 3 are exercised directly here, not just 0 and 1.
    for fixture in [
        r##"r"x"serial_println!"##,
        r##"r#"x"#serial_println!"##,
        r####"r##"x"##serial_println!"####,
        r#####"r###"x"###serial_println!"#####,
    ] {
        let mask = code_mask(fixture);
        assert_eq!(code_offsets(fixture, &mask, "serial_println!"),
                   vec![fixture.find("serial_println!").unwrap()]);
    }
    // A skipped ordinary identifier byte stays true in the default mask.
    // A skipped raw opener instead changes lexical state: the embedded quote
    // closes an ordinary string, hiding the real token after the raw close.
    // Exercised at a 0-then-1 hash boundary and again at a 1-then-2 hash
    // boundary, so the compound-skip fix is checked past the smallest counts too.
    for fixture in [
        r###"r"x"r#"a"b"#serial_println!"###,
        r######"r#"x"#r##"a"b"##serial_println!"######,
    ] {
        let mask = code_mask(fixture);
        assert_eq!(code_offsets(fixture, &mask, "serial_println!"),
                   vec![fixture.find("serial_println!").unwrap()]);
    }
}
