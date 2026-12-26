use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;
#[path = "shared_coreproof/mutation_leg_mask.rs"]
mod mutation_leg_mask;
#[path = "shared_unsafe/claims.rs"]
mod unsafe_claims;

/// Sources this ratchet reads that carry a planted mutation leg.
const MUTATION_LEG_SOURCES: &[&str] = &["kernel/src/task/scheduler.rs", "kernel/src/task/process_task.rs", "kernel/src/syscall/futex.rs"];

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn repo_text(relative: &str) -> String {
    fs::read_to_string(repo_root().join(relative))
        .unwrap_or_else(|_| panic!("read repository file {relative}"))
}

/// `process_task.rs` followed by `reclaim_queue.rs`, the child module that
/// holds the reclaim queues' publisher, enqueue and unpark sweep.
fn process_task_and_reclaim_queue() -> String {
    repo_text("kernel/src/task/process_task.rs") + "\n" + &repo_text("kernel/src/task/reclaim_queue.rs")
}

/// Parse a `const NAME: u64 = 1_234;`-shaped declaration's numeric value out
/// of source text. #522 C5 fix pass (V-6): a prior ratchet asserted a
/// relationship between two `u64` literals bound directly in the TEST body
/// (`let gate_ceiling_milliseconds = 45_000u64; ...`), which cannot redden for
/// any change to the source constants it was meant to describe. Every caller
/// of this helper instead reads the real value out of the kernel source, so a
/// changed constant is what the assertion sees. claim-lint:ok: #522 C5 fix
/// pass V-6; proven by `parse_u64_const_reads_real_values` below and by
/// `fix_pass_v3_watchdog_and_test_phase_budgets_fit_under_hard_timeout`'s own
/// mutation transcript.
fn parse_u64_const(source: &str, name: &str) -> u64 {
    let marker = format!("{name}: u64 = ");
    let at = source
        .find(&marker)
        .unwrap_or_else(|| panic!("const {name} not found in source"));
    let digits_start = at + marker.len();
    let rest = &source[digits_start..];
    let digits_end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '_'))
        .unwrap_or(rest.len());
    rest[..digits_end]
        .replace('_', "")
        .parse::<u64>()
        .unwrap_or_else(|_| panic!("const {name} value {:?} not a parseable u64", &rest[..digits_end]))
}

#[test]
fn parse_u64_const_reads_real_values() {
    let source = "    pub const FOO: u64 = 45_000;\n    pub const BAR: u64 = 1;\n";
    assert_eq!(parse_u64_const(source, "FOO"), 45_000);
    assert_eq!(parse_u64_const(source, "BAR"), 1);
}

fn rust_sources_below(relative: &str) -> &'static Vec<(String, String)> {
    fn visit(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
        for entry in fs::read_dir(dir).expect("read source directory") {
            let path = entry.expect("read directory entry").path();
            if path.is_dir() {
                visit(root, &path, out);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                let relative = path
                    .strip_prefix(root)
                    .expect("source below repository root")
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((
                    relative,
                    fs::read_to_string(path).expect("read Rust source"),
                ));
            }
        }
    }

    // Test mutations use private copies; the repository snapshot is read once.
    static KERNEL_SOURCES: OnceLock<Vec<(String, String)>> = OnceLock::new();
    static SYSCALL_SOURCES: OnceLock<Vec<(String, String)>> = OnceLock::new();
    let sources = match relative {
        "kernel/src" => &KERNEL_SOURCES,
        "kernel/src/syscall" => &SYSCALL_SOURCES,
        _ => panic!("uncached source root {relative}"),
    };
    sources.get_or_init(|| {
        let root = repo_root();
        let mut sources = Vec::new();
        visit(&root, &root.join(relative), &mut sources);
        sources.sort_by(|left, right| left.0.cmp(&right.0));
        sources
    })
}

fn with_synthetic_source(
    sources: &[(String, String)],
    path: &str,
    synthetic_source: &str,
) -> Vec<(String, String)> {
    let mut perturbed = sources.to_vec();
    perturbed.push((path.to_owned(), synthetic_source.to_owned()));
    perturbed.sort_by(|left, right| left.0.cmp(&right.0));
    perturbed
}

fn with_replaced_source(
    sources: &[(String, String)],
    path: &str,
    replacement: String,
) -> Vec<(String, String)> {
    sources
        .iter()
        .map(|(candidate, contents)| {
            if candidate == path {
                (candidate.clone(), replacement.clone())
            } else {
                (candidate.clone(), contents.clone())
            }
        })
        .collect()
}

fn source<'a>(sources: &'a [(String, String)], path: &str) -> &'a str {
    &sources
        .iter()
        .find(|(candidate, _)| candidate == path)
        .unwrap_or_else(|| panic!("missing source {path}"))
        .1
}

/// `raw_code_mask`, with every compiled-out core-proof mutation leg additionally
/// masked out. See `shared_coreproof/mutation_leg_mask.rs` for why the exemption
/// exists and exactly how narrow it is.
fn code_mask(source: &str) -> Rc<Vec<bool>> {
    // Mutation legs copy the whole kernel snapshot but usually change one file.
    // Reuse lexical work keyed by complete text rather than path, address or length:
    // a private mutation (including a same-length edit) must get its own mask.
    // Each test thread drops its cache when it finishes.
    thread_local! {
        static MASKS: RefCell<HashMap<String, Rc<Vec<bool>>>> = RefCell::new(HashMap::new());
    }
    MASKS.with(|masks| {
        let mut masks = masks.borrow_mut();
        if let Some(mask) = masks.get(source) {
            return Rc::clone(mask);
        }
        let mut mask = raw_code_mask(source);
        mutation_leg_mask::apply(source, &mut mask);
        let mask = Rc::new(mask);
        masks.insert(source.to_owned(), Rc::clone(&mask));
        mask
    })
}

fn raw_code_mask(source: &str) -> Vec<bool> {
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
                for hash in 1..=hashes {
                    mask[index + hash] = false;
                }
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
                index += 1;
                continue;
            }
        }
        index += 1;
    }
    mask
}

fn code_offsets(source: &str, mask: &[bool], needle: &str) -> Vec<usize> {
    source
        .match_indices(needle)
        .filter_map(|(offset, _)| mask.get(offset).copied().unwrap_or(false).then_some(offset))
        .collect()
}

fn identifier_byte(byte: u8) -> bool {
    byte == b'_' || byte.is_ascii_alphanumeric() || !byte.is_ascii()
}

fn identifier_offsets(source: &str, mask: &[bool], identifier: &str) -> Vec<usize> {
    let bytes = source.as_bytes();
    code_offsets(source, mask, identifier)
        .into_iter()
        .filter(|offset| {
            let end = *offset + identifier.len();
            !offset
                .checked_sub(1)
                .and_then(|before| bytes.get(before))
                .is_some_and(|byte| identifier_byte(*byte))
                && !bytes.get(end).is_some_and(|byte| identifier_byte(*byte))
        })
        .collect()
}

/// Offsets of identifiers whose final bytes are `suffix`. The identifier's
/// start may precede the suffix, but its end must coincide with the suffix end.
fn identifier_suffix_offsets(source: &str, mask: &[bool], suffix: &str) -> Vec<usize> {
    let bytes = source.as_bytes();
    code_offsets(source, mask, suffix)
        .into_iter()
        .filter(|offset| {
            let end = *offset + suffix.len();
            !bytes.get(end).is_some_and(|byte| identifier_byte(*byte))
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
                depth -= 1;
                if depth == 0 {
                    return Some(&source[start..index + 1]);
                }
            }
            _ => {}
        }
    }
    None
}

/// Code text with comments and string literals removed and whitespace
/// collapsed, so a structural pin compares what the compiler sees rather than
/// one formatting of it.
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

/// Every named `static` and its declared type, without depending on line layout.
fn static_declaration_types(source: &str) -> BTreeMap<String, Vec<String>> {
    let mask = code_mask(source);
    let bytes = source.as_bytes();
    let mut declarations: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for static_offset in identifier_offsets(source, &mask, "static") {
        let Some(mut cursor) = next_code(source, &mask, static_offset + "static".len()) else {
            continue;
        };
        if source[cursor..].starts_with("mut")
            && identifier_offsets(source, &mask, "mut").contains(&cursor)
        {
            let Some(after_mut) = next_code(source, &mask, cursor + "mut".len()) else {
                continue;
            };
            cursor = after_mut;
        }
        if !identifier_byte(bytes[cursor]) {
            continue;
        }
        let name_start = cursor;
        while cursor < bytes.len() && mask[cursor] && identifier_byte(bytes[cursor]) {
            cursor += 1;
        }
        let name = &source[name_start..cursor];
        let Some(colon) = next_code(source, &mask, cursor) else {
            continue;
        };
        if bytes[colon] != b':' {
            continue;
        }
        let Some(type_start) = next_code(source, &mask, colon + 1) else {
            continue;
        };
        let mut paren_depth = 0usize;
        let mut bracket_depth = 0usize;
        let mut brace_depth = 0usize;
        let mut angle_depth = 0usize;
        let mut type_end = None;
        for index in type_start..bytes.len() {
            if !mask[index] {
                continue;
            }
            match bytes[index] {
                b'(' => paren_depth += 1,
                b')' => paren_depth = paren_depth.saturating_sub(1),
                b'[' => bracket_depth += 1,
                b']' => bracket_depth = bracket_depth.saturating_sub(1),
                b'{' => brace_depth += 1,
                b'}' => brace_depth = brace_depth.saturating_sub(1),
                b'<' => angle_depth += 1,
                b'>' => angle_depth = angle_depth.saturating_sub(1),
                b'=' if paren_depth == 0
                    && bracket_depth == 0
                    && brace_depth == 0
                    && angle_depth == 0 =>
                {
                    type_end = Some(index);
                    break;
                }
                _ => {}
            }
        }
        if let Some(type_end) = type_end {
            declarations
                .entry(name.to_owned())
                .or_default()
                .push(normalized_code(&source[type_start..type_end]));
        }
    }
    declarations
}

fn irqsave_wrapper_type(declared_type: &str) -> bool {
    let compact = declared_type.replace(' ', "").to_ascii_lowercase();
    compact.contains("irq")
        && (compact.contains("mutex") || compact.contains("lock"))
        && !compact.starts_with("mutex<")
        && !compact.starts_with("spin::mutex<")
}

/// The statements inside a brace-matched block returned by `braced_block`.
fn block_statements(block: &str) -> Option<&str> {
    let mask = code_mask(block);
    let open = (0..block.len()).find(|index| mask[*index] && block.as_bytes()[*index] == b'{')?;
    let close = block.len().checked_sub(1)?;
    (block.as_bytes()[close] == b'}' && open < close).then(|| &block[open + 1..close])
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

#[derive(Clone, Debug)]
struct RustFunctionShape<'a> {
    path: &'a str,
    name: String,
    body: &'a str,
}

fn kernel_function_shapes(sources: &[(String, String)]) -> Vec<RustFunctionShape<'_>> {
    let mut functions = Vec::new();
    for (path, contents) in sources {
        for (name, bodies) in module_function_bodies(contents) {
            for body in bodies {
                functions.push(RustFunctionShape {
                    path,
                    name: name.clone(),
                    body,
                });
            }
        }
    }
    functions
}

fn direct_call_offsets(body: &str, callee: &str) -> Vec<usize> {
    let mask = code_mask(body);
    let bytes = body.as_bytes();
    identifier_offsets(body, &mask, callee)
        .into_iter()
        .filter(|offset| {
            let mut cursor = *offset + callee.len();
            while cursor < bytes.len() && (!mask[cursor] || bytes[cursor].is_ascii_whitespace()) {
                cursor += 1;
            }
            bytes.get(cursor) == Some(&b'(')
        })
        .collect()
}

fn module_stem(path: &str) -> &str {
    path.rsplit('/')
        .next()
        .and_then(|file| file.strip_suffix(".rs"))
        .unwrap_or(path)
}

fn call_names_module(body: &str, call: usize, module: &str) -> bool {
    let mask = code_mask(body);
    let bytes = body.as_bytes();
    let mut cursor = call;
    while cursor > 0 && (!mask[cursor - 1] || bytes[cursor - 1].is_ascii_whitespace()) {
        cursor -= 1;
    }
    if cursor < 2 || &body[cursor - 2..cursor] != "::" {
        return false;
    }
    cursor -= 2;
    while cursor > 0 && (!mask[cursor - 1] || bytes[cursor - 1].is_ascii_whitespace()) {
        cursor -= 1;
    }
    let end = cursor;
    while cursor > 0 && mask[cursor - 1] && identifier_byte(bytes[cursor - 1]) {
        cursor -= 1;
    }
    &body[cursor..end] == module
}

fn calls_to_function(
    caller: &RustFunctionShape<'_>,
    callee: &RustFunctionShape<'_>,
) -> Vec<usize> {
    direct_call_offsets(caller.body, &callee.name)
        .into_iter()
        .filter(|offset| {
            let prefix = &caller.body[..*offset];
            let qualified = prefix.trim_end().ends_with("::");
            if qualified {
                call_names_module(caller.body, *offset, module_stem(callee.path))
            } else {
                caller.path == callee.path
            }
        })
        .collect()
}

fn closure_ranges(body: &str, wrapper: &str) -> Vec<(usize, usize)> {
    let mask = code_mask(body);
    identifier_offsets(body, &mask, wrapper)
        .into_iter()
        .filter_map(|offset| {
            let block = braced_block(body, &mask, offset)?;
            let open = (offset..body.len())
                .find(|index| mask[*index] && body.as_bytes()[*index] == b'{')?;
            if !normalized_code(&body[offset..open]).contains("||") {
                return None;
            }
            Some((open, offset + block.len()))
        })
        .collect()
}

fn irq_disabled_else_ranges(body: &str) -> Vec<(usize, usize)> {
    let mask = code_mask(body);
    let mut ranges = Vec::new();
    for enabled_call in code_offsets(body, &mask, "are_enabled()") {
        let statement_start = body[..enabled_call]
            .rmatch_indices([';', '{'])
            .next()
            .map(|(offset, _)| offset + 1)
            .unwrap_or(0);
        let assignment = &body[statement_start..enabled_call];
        let Some(equals) = assignment.rfind('=') else {
            continue;
        };
        let Some(binding) = assignment[..equals].split_whitespace().last() else {
            continue;
        };
        if !assignment.split_whitespace().any(|token| token == "let")
            || !binding.bytes().all(identifier_byte)
        {
            continue;
        }

        let if_needle = format!("if {binding}");
        for if_offset in code_offsets(body, &mask, &if_needle)
            .into_iter()
            .filter(|offset| *offset > enabled_call)
        {
            let Some(then_block) = braced_block(body, &mask, if_offset) else {
                continue;
            };
            let then_end = then_block.as_ptr() as usize - body.as_ptr() as usize + then_block.len();
            let Some(else_relative) = identifier_offsets(&body[then_end..], &mask[then_end..], "else")
                .into_iter()
                .next()
            else {
                continue;
            };
            let else_offset = then_end + else_relative;
            let Some(else_block) = braced_block(body, &mask, else_offset) else {
                continue;
            };
            let start = else_block.as_ptr() as usize - body.as_ptr() as usize;
            ranges.push((start, start + else_block.len()));
            break;
        }
    }
    ranges
}

/// Any architectural interrupt-enable in `body` between `from` and `site`, at
/// any nesting depth. Used only to REJECT an otherwise-admitted shape, so being
/// liberal here is the conservative direction: an enable that could not actually
/// run still costs the site its admission and reddens the ratchet.
fn enable_between(body: &str, mask: &[bool], from: usize, site: usize) -> bool {
    ["enable_interrupts()", "interrupts::enable()"]
        .iter()
        .flat_map(|needle| code_offsets(body, mask, needle))
        .any(|offset| from <= offset && offset < site)
}

/// The open-brace offset of each block lexically containing `target`,
/// outermost first.
fn enclosing_blocks(body: &str, mask: &[bool], target: usize) -> Vec<usize> {
    let bytes = body.as_bytes();
    let mut stack = Vec::new();
    for index in 0..target.min(bytes.len()) {
        if !mask[index] {
            continue;
        }
        match bytes[index] {
            b'{' => stack.push(index),
            b'}' => {
                stack.pop();
            }
            _ => {}
        }
    }
    stack
}

/// The last `;`, `{` or `}` in code before `offset`: where the statement that
/// `offset` belongs to starts, and therefore where its attributes sit.
fn statement_start(body: &str, mask: &[bool], offset: usize) -> usize {
    let bytes = body.as_bytes();
    (0..offset)
        .rev()
        .find(|index| mask[*index] && matches!(bytes[*index], b';' | b'{' | b'}'))
        .map_or(0, |index| index + 1)
}

/// Whether entering the block opened at `open` is unconditional.
///
/// Only a bare `{ … }` statement block whose preceding code byte is `;` or `{`,
/// or which opens the body, and an `unsafe { … }` block, qualify. Everything
/// else is treated as conditional -- `if`/`else`/`match` arms, `while`/`for`/
/// `loop` bodies, closure bodies, and a labelled block a `break` can leave
/// early -- because a mask placed inside one of those can be skipped on the way
/// to a later acquisition. Unknown introducers fall on the conditional side by
/// construction: the identifier scan admits the single literal `unsafe` and no
/// other.
///
/// Review rounds 2 and 3, finding B2 (second half). A `}` sitting directly
/// before `open` used to be admitted unconditionally, on the theory that it
/// closes a separate, already-complete preceding statement. Round 2 confirmed
/// that theory false and tried to keep the arm by matching the `}` back to its
/// opening `{` and reading what introduced THAT block. Round 3 laundered the
/// repaired arm twice more: in `if unsafe { .. } && unsafe { .. } { disable(); }`
/// and in `if if flag { true } else { false } { disable(); }` that introducer
/// resolves to text which is not one of `if`/`while`/`for`/`match`, so a
/// still-conditional disable was admitted.
///
/// The admission is DELETED here rather than narrowed a third time: a block
/// whose preceding code byte is `}` is conditional, full stop. That also
/// refuses a genuinely unconditional bare block written directly after an `if`
/// statement, which costs such a site its local admission and reddens the
/// ratchet -- the conservative direction, and no site in the censused tree is
/// in it: the census totals are unchanged across the deletion, 28 sites in 27
/// functions, 22 local, 6 caller-derived, 0 unadmitted, before and after.
/// Legs 16-20 of `scheduler_lock_irq_shape_ratchet_is_not_vacuous` are the five
/// shapes shown to launder one of the two earlier spellings of this arm.
fn block_is_unconditional(body: &str, mask: &[bool], open: usize) -> bool {
    let bytes = body.as_bytes();
    let mut cursor = open;
    while cursor > 0 && (!mask[cursor - 1] || bytes[cursor - 1].is_ascii_whitespace()) {
        cursor -= 1;
    }
    if cursor == 0 {
        return true;
    }
    if bytes[cursor - 1] == b'}' {
        return false;
    }
    if bytes[cursor - 1] == b';' || bytes[cursor - 1] == b'{' {
        return true;
    }
    let end = cursor;
    while cursor > 0 && mask[cursor - 1] && identifier_byte(bytes[cursor - 1]) {
        cursor -= 1;
    }
    &body[cursor..end] == "unsafe"
}

/// Whether the interrupt disable at `disable` runs on each path from the top of
/// `body` to `site`.
///
/// The disable dominates when each block it sits inside that the site does NOT
/// also sit inside is entered unconditionally, and when neither that outermost
/// non-shared construct nor the disable's own statement is `#[cfg]`-gated -- a
/// text ratchet cannot see which target or feature profile compiles an
/// attributed statement, so an attributed mask is not counted for any of them.
fn disable_dominates_site(body: &str, mask: &[bool], disable: usize, site: usize) -> bool {
    if disable >= site {
        return false;
    }
    let disable_chain = enclosing_blocks(body, mask, disable);
    let site_chain = enclosing_blocks(body, mask, site);
    let unshared: Vec<usize> = disable_chain
        .iter()
        .copied()
        .filter(|open| !site_chain.contains(open))
        .collect();
    if !unshared
        .iter()
        .all(|open| block_is_unconditional(body, mask, *open))
    {
        return false;
    }
    let construct = unshared.first().copied().unwrap_or(disable);
    [construct, disable].into_iter().all(|offset| {
        !body[statement_start(body, mask, offset)..offset].contains("#[cfg")
    })
}

/// Whether the acquisition at `site` is masked by a shape visible in `body`.
///
/// Three admission shapes, each one SCOPED rather than positional -- the site
/// must be reached only with interrupts already off:
///
/// * lexically inside a `without_interrupts` / `arch_without_interrupts`
///   closure;
/// * lexically inside the false arm of an `if` on a value read from
///   `are_enabled()`;
/// * after an architectural `disable_interrupts()` that DOMINATES the site (see
///   `disable_dominates_site`).
///
/// In each of the three, an architectural enable between the shape and the site
/// takes the admission away again.
///
/// Review round 1, finding B2. The third arm used to be a bare positional
/// search: any textually earlier `disable_interrupts()` with no later
/// `enable_interrupts()` admitted the site, at any nesting depth and under any
/// condition. Two mutation probes laundered an unmasked
/// `try_lock_scheduler()` -- #790's exact producer -- past it and the ratchet
/// stayed green for both: `if false { disable(); }` prepended to the function,
/// and a realistic guarded early return, `if … { unsafe { disable(); } return
/// None; }`, whose mask a `Drop` guard would restore so that no textual enable
/// ever follows. Deleting the arm outright was measured and rejected: it is
/// load-bearing for `schedule_from_kernel` and `schedule_terminated_from_exit`,
/// whose straight-line `unsafe { disable_interrupts(); }` at function entry is
/// what admits `lock_for_context_switch` and `lock_scheduler` through the caller
/// derivation. Dominance is what separates those two from the probes, so that is
/// what the arm now requires. Both probes are permanent red legs, and both real
/// shapes permanent green legs, in
/// `scheduler_lock_irq_shape_ratchet_is_not_vacuous`. claim-lint:ok: #790 -- the
/// `None` above is probe (b)'s Rust return value, not a universal claim, and 6 of
/// 6 shapes this arm refuses are legs in that test.
fn acquisition_is_locally_irq_safe(body: &str, site: usize) -> bool {
    let mask = code_mask(body);
    let in_range = |range: &(usize, usize)| range.0 <= site && site < range.1;
    if ["without_interrupts", "arch_without_interrupts"]
        .into_iter()
        .flat_map(|wrapper| closure_ranges(body, wrapper))
        .chain(irq_disabled_else_ranges(body))
        .any(|range| in_range(&range) && !enable_between(body, &mask, range.0, site))
    {
        return true;
    }

    ["disable_interrupts()", "interrupts::disable()"]
        .iter()
        .flat_map(|needle| code_offsets(body, &mask, needle))
        .any(|disable| {
            disable_dominates_site(body, &mask, disable, site)
                && !enable_between(body, &mask, disable, site)
        })
}

fn assembly_branch_targets(section: &str) -> BTreeSet<String> {
    section
        .lines()
        .filter_map(|line| {
            let code = line.split("//").next()?.trim();
            let mut fields = code.split_whitespace();
            let branch = fields.next()?;
            let target = fields.next()?.trim_end_matches(',');
            (branch == "b"
                && target
                    .bytes()
                    .all(|byte| identifier_byte(byte) || byte == b'.'))
            .then(|| target.to_owned())
        })
        .collect()
}

fn assembly_label_body<'a>(assembly: &'a str, label: &str) -> Option<&'a str> {
    let marker = format!("\n{label}:");
    let start = assembly.find(&marker)? + 1;
    let remainder = &assembly[start + label.len() + 1..];
    let end = remainder
        .match_indices('\n')
        .filter_map(|(offset, _)| {
            let line = remainder[offset + 1..].lines().next()?;
            let candidate = line.strip_suffix(':')?;
            (!candidate.is_empty()
                && !candidate.starts_with('.')
                && candidate
                    .as_bytes()
                    .first()
                    .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
                && candidate
                    .bytes()
                    .all(|byte| identifier_byte(byte)))
            .then_some(offset + 1)
        })
        .next()
        .unwrap_or(remainder.len());
    Some(&assembly[start..start + label.len() + 1 + end])
}

fn assembly_external_calls(body: &str) -> BTreeSet<String> {
    body.lines()
        .filter_map(|line| {
            let code = line.split("//").next()?.split(';').next()?.trim();
            let mut fields = code.split_whitespace();
            let instruction = fields.next()?;
            let target = fields.next()?.trim_end_matches(',');
            matches!(instruction, "bl" | "call").then(|| target.to_owned())
        })
        .collect()
}

/// `path::name` for each `#[no_mangle]`/`#[unsafe(no_mangle)]` function
/// definition in `sources`, keyed by the exported symbol name.
///
/// Review round 3, finding n1. Assembly links by symbol, so a name an entry
/// stub branches to can only be one of these definitions; an ordinary Rust
/// function that happens to share the name is a different symbol and must not
/// inherit the entry's admission.
fn no_mangle_definitions(sources: &[(String, String)]) -> BTreeMap<String, BTreeSet<String>> {
    let mut definitions: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (path, contents) in sources {
        let mask = code_mask(contents);
        let bytes = contents.as_bytes();
        let mut in_file: Vec<(usize, String)> = Vec::new();
        for offset in identifier_offsets(contents, &mask, "fn") {
            let mut cursor = offset + "fn".len();
            while cursor < bytes.len() && (!mask[cursor] || bytes[cursor].is_ascii_whitespace()) {
                cursor += 1;
            }
            let start = cursor;
            while cursor < bytes.len() && mask[cursor] && identifier_byte(bytes[cursor]) {
                cursor += 1;
            }
            if cursor > start {
                in_file.push((offset, contents[start..cursor].to_owned()));
            }
        }
        for attribute in identifier_offsets(contents, &mask, "no_mangle") {
            let Some((offset, name)) = in_file.iter().find(|(offset, _)| *offset > attribute)
            else {
                continue;
            };
            // An attribute sits directly on its item, so a statement start may
            // not lie between them. `statement_start` is the last statement or
            // block boundary in code before the `fn` keyword: if it is past the
            // attribute, this `no_mangle` belongs to an earlier item (a static,
            // say) and not to the function found here.
            if statement_start(contents, &mask, *offset) > attribute {
                continue;
            }
            definitions
                .entry(name.clone())
                .or_default()
                .insert(path.clone());
        }
    }
    definitions
}


/// Review round 2, finding m7. The vector-table end used to be a prose-comment
/// banner (`/*\n * Exception handlers`), pinned to the exact wording of a
/// comment rather than to anything the assembler enforces -- reflowing that
/// comment would panic this function. The table's own `.section
/// .text.vectors` closes at the next `.section` directive, which is where
/// the assembler's own section boundary sits, so anchoring there survives a
/// comment edit the way the boot.S/interrupts.rs/breakpoint_entry.asm/
/// timer_entry.asm PATH anchors already do -- loud panic on drift, but no
/// longer wired to prose.
///
/// Review round 3, finding n1. This set used to be bare NAMES, so any
/// function anywhere below `kernel/src` sharing a name with an entry symbol
/// inherited its admission -- and `timer_interrupt_handler` really is defined
/// twice in this tree, once per architecture. Each name is now resolved to the
/// file that defines it: an assembly-branched symbol to its `#[no_mangle]`
/// definitions, since that is the only kind of definition an assembly branch
/// can reach, and an x86 IDT handler to the module whose `.set_handler_fn(..)`
/// names it, which is where Rust resolves that unqualified identifier. A name
/// the resolution cannot place contributes no identity at all, which costs its
/// callers the derivation and reddens the ratchet rather than admitting them.
fn derived_interrupt_entry_identities(sources: &[(String, String)]) -> BTreeSet<String> {
    const X86_IDT_PATH: &str = "kernel/src/interrupts.rs";
    let no_mangle = no_mangle_definitions(sources);
    let mut identities = BTreeSet::new();
    let mut names = BTreeSet::new();

    let arm_vectors = repo_text("kernel/src/arch_impl/aarch64/boot.S");
    let vector_start = arm_vectors
        .find("exception_vectors:")
        .expect("AArch64 vector table label");
    let vector_end = arm_vectors[vector_start..]
        .find("\n.section")
        .map(|offset| vector_start + offset)
        .expect("AArch64 vector table end");
    for handler in assembly_branch_targets(&arm_vectors[vector_start..vector_end]) {
        if let Some(body) = assembly_label_body(&arm_vectors, &handler) {
            names.extend(assembly_external_calls(body));
        }
    }

    for path in [
        "kernel/src/interrupts/breakpoint_entry.asm",
        "kernel/src/interrupts/timer_entry.asm",
    ] {
        let entry = repo_text(path);
        let externs: BTreeSet<String> = entry
            .lines()
            .filter_map(|line| line.trim().strip_prefix("extern ").map(str::to_owned))
            .collect();
        names.extend(
            assembly_external_calls(&entry)
                .into_iter()
                .filter(|target| externs.contains(target)),
        );
    }

    for name in names {
        for path in no_mangle.get(&name).into_iter().flatten() {
            identities.insert(format!("{path}::{name}"));
        }
    }

    let x86_idt = repo_text(X86_IDT_PATH);
    let idt_mask = code_mask(&x86_idt);
    for setter in code_offsets(&x86_idt, &idt_mask, ".set_handler_fn(") {
        let start = setter + ".set_handler_fn(".len();
        let end = x86_idt[start..]
            .find(')')
            .map(|offset| start + offset)
            .expect("x86 IDT handler close parenthesis");
        let handler = x86_idt[start..end].trim();
        if handler.bytes().all(identifier_byte) {
            identities.insert(format!("{X86_IDT_PATH}::{handler}"));
        }
    }

    identities
}

fn function_is_entered_with_irqs_masked(
    target: usize,
    functions: &[RustFunctionShape<'_>],
    entry_identities: &BTreeSet<String>,
    memo: &mut BTreeMap<usize, bool>,
    visiting: &mut BTreeSet<usize>,
) -> bool {
    if let Some(result) = memo.get(&target) {
        return *result;
    }
    let identity = format!(
        "{}::{}",
        functions[target].path, functions[target].name
    );
    if entry_identities.contains(&identity) {
        memo.insert(target, true);
        return true;
    }
    if !visiting.insert(target) {
        return false;
    }

    let mut saw_caller = false;
    let mut safe = true;
    for (caller_index, caller) in functions.iter().enumerate() {
        let calls = calls_to_function(caller, &functions[target]);
        if calls.is_empty() {
            continue;
        }
        saw_caller = true;
        for call in calls {
            if !acquisition_is_locally_irq_safe(caller.body, call)
                && !function_is_entered_with_irqs_masked(
                    caller_index,
                    functions,
                    entry_identities,
                    memo,
                    visiting,
                )
            {
                safe = false;
            }
        }
    }
    visiting.remove(&target);
    let result = saw_caller && safe;
    memo.insert(target, result);
    result
}

/// One census row per scheduler-lock acquisition site, plus the failures.
///
/// The rows are what the ratchet prints under `--nocapture`, so the scope and
/// the per-site reason a site is admitted are re-derivable from a single command
/// instead of from an instrumented one-off copy of this file (review round 1,
/// m4). `failures` is a subset by construction: a row with neither admission
/// column set is a failure.
struct SchedulerLockIrqCensus {
    rows: Vec<String>,
    failures: Vec<String>,
}

fn scheduler_lock_irq_shape_census(sources: &[(String, String)]) -> SchedulerLockIrqCensus {
    let functions = kernel_function_shapes(sources);
    let entry_identities = derived_interrupt_entry_identities(sources);
    let raw_needles = ["SCHEDULER.lock()", "SCHEDULER.try_lock()"];
    let mut primitive_names = BTreeSet::new();
    for function in &functions {
        let mask = code_mask(function.body);
        if raw_needles
            .iter()
            .any(|needle| !code_offsets(function.body, &mask, needle).is_empty())
        {
            primitive_names.insert(function.name.clone());
        }
    }
    if primitive_names.is_empty() {
        return SchedulerLockIrqCensus {
            rows: Vec::new(),
            failures: vec!["scheduler lock primitive census is empty".to_owned()],
        };
    }

    let mut rows = Vec::new();
    let mut sites = 0usize;
    let mut locally_masked = 0usize;
    let mut caller_derived = 0usize;
    let mut unadmitted = 0usize;
    let mut censused_functions = BTreeSet::new();
    let mut failures = BTreeSet::new();
    let mut memo = BTreeMap::new();
    for (function_index, function) in functions.iter().enumerate() {
        let mask = code_mask(function.body);
        let acquisitions: Vec<usize> = raw_needles
            .iter()
            .flat_map(|needle| code_offsets(function.body, &mask, needle))
            .chain(
                primitive_names
                    .iter()
                    .flat_map(|primitive| direct_call_offsets(function.body, primitive)),
            )
            .collect();
        for site in acquisitions {
            let identity = format!("{}::{}", function.path, function.name);
            sites += 1;
            censused_functions.insert(identity.clone());
            let local = acquisition_is_locally_irq_safe(function.body, site);
            if local {
                locally_masked += 1;
            }
            let derived = !local
                && function_is_entered_with_irqs_masked(
                    function_index,
                    &functions,
                    &entry_identities,
                    &mut memo,
                    &mut BTreeSet::new(),
                );
            if derived {
                caller_derived += 1;
            }
            rows.push(format!(
                "site {identity} local_mask={local} caller_derived={derived}"
            ));
            if !local && !derived {
                unadmitted += 1;
                failures.insert(identity);
            }
        }
    }
    rows.sort();
    rows.push(format!(
        "derived primitive spellings: {}",
        primitive_names.iter().cloned().collect::<Vec<_>>().join(", ")
    ));
    rows.push(format!(
        "totals: {sites} acquisition sites in {} functions; {locally_masked} admitted by a local mask shape, {caller_derived} by caller derivation, {unadmitted} unadmitted",
        censused_functions.len()
    ));
    SchedulerLockIrqCensus {
        rows,
        failures: failures.into_iter().collect(),
    }
}

fn scheduler_lock_irq_shape_failures(sources: &[(String, String)]) -> Vec<String> {
    scheduler_lock_irq_shape_census(sources).failures
}

/// Ratchet against same-CPU IRQ self-deadlock on the scheduler lock (#790).
///
/// Scope, as measured rather than asserted: the census reaches 31 acquisition
/// sites in 30 functions below `kernel/src`, of which 25 are admitted by a
/// local mask shape and 6 by reverse-call-graph derivation. The instrumented
/// per-site classification is recorded at
/// planning/green-program/aarch64-testing/789-slice2/.
///
/// Those numbers are a running measurement, not a pin: nothing here asserts
/// them, so a new masked acquisition is admitted by its SHAPE and this prose
/// is what has to be re-read against the printed totals. It said 28/27/22/6
/// when failure-capture PR-7 ran the suite; before that PR added its own site
/// the tree already printed 30/29/24/6 -- sites, functions and locally-masked
/// each two higher, for reasons unrelated to PR-7. PR-7's own site --
/// `task::scheduler::with_lockup_oracle_hold`, admitted locally, with no
/// exemption and no name in this file -- added one more to each of those same
/// three counts, landing at the current 31/30/25/6. Caller-derived stayed 6
/// throughout.
///
/// A site is admitted locally when it is lexically inside an
/// `arch_without_interrupts`/`without_interrupts` closure, or inside the false
/// arm of an `if` on a value read from `are_enabled()`, with no architectural
/// interrupt-enable between the region's start and the site. Both shapes are
/// scoped ranges: a mask that merely appears earlier in the function does not
/// admit anything (review round 1, B2 — see `acquisition_is_locally_irq_safe`).
/// An unwrapped callee is admitted only when each of its callers is itself
/// admitted or the reverse call graph bottoms out at an interrupt/exception
/// entry symbol, and those roots are derived from the AArch64 vector table and
/// the x86 IDT and assembly stubs rather than a hand-maintained name list.
/// Each root is path-qualified to the file that defines it, so a function that
/// merely shares a name with an entry symbol is not admitted as one (review
/// round 3, n1 -- see `derived_interrupt_entry_identities`).
/// Functions holding raw `SCHEDULER.lock`/`try_lock` define the primitive set
/// dynamically, so the caller derivation covers the raw mutex and both
/// scheduler helper spellings; an empty primitive census fails rather than
/// passing vacuously.
///
/// Limits of this ratchet (review round 3, findings n2-n4). It is a text
/// ratchet over source shape, so it does not certify runtime lock ordering,
/// and does not see a mask restored through a value it cannot name.
/// Four narrowings are worth naming outright:
///
/// * The mask recognizer TRUSTS the identifiers `without_interrupts` and
///   `arch_without_interrupts`. It does not resolve what those items name,
///   so a same-named wrapper that did not in fact mask would be believed (n2).
/// * The closure-range admission is LEXICAL. A closure created inside a mask
///   and executed later, outside it, would be admitted anyway. No such site
///   exists in the censused surface today: of the 28 sites, the 22 admitted
///   locally sit either in an `arch_without_interrupts`/`without_interrupts`
///   call, whose closure that API runs synchronously, or in one of the two
///   non-closure shapes (n3).
/// * SYNCHRONOUS exceptions are outside the model. On AArch64 the
///   mask is `msr daifset, #3`, which sets I and F only, so a synchronous
///   exception is still taken inside a masked window. What makes that safe
///   today is not the mask: it is that
///   `kernel/src/arch_impl/aarch64/exception.rs` reaches BLOCKING scheduler
///   acquisitions only on EL0-sourced arms, and takes the try_lock-based
///   `*_best_effort` spellings on the EL1-sourced arms precisely because EL1
///   may have faulted while already holding SCHEDULER (n4).
/// * No gate on this repository invokes it -- see
///   `scripts/run-structure-tests.sh` and the review-round-1 section of the
///   slice-2 evidence doc for the exact standing of that gap.
///
/// `scheduler_lock_irq_shape_ratchet_is_not_vacuous` carries the red legs that
/// keep it from certifying by accident.
#[test]
fn scheduler_lock_acquisitions_are_irq_safe_by_shape() {
    let sources = rust_sources_below("kernel/src");
    let census = scheduler_lock_irq_shape_census(&sources);
    for row in &census.rows {
        eprintln!("{row}");
    }
    for failure in &census.failures {
        eprintln!("scheduler lock acquired with interrupts enabled: {failure}");
    }
    assert!(
        census.failures.is_empty(),
        "{} scheduler-lock acquisition function(s) lack structural IRQ masking",
        census.failures.len()
    );
}

#[test]
fn a_fatal_el1_redirect_cannot_abandon_its_scheduler_guard() {
    let source = repo_text("kernel/src/task/scheduler.rs");
    let body = function_body(&source, "switch_to_idle_best_effort");
    let park_with_local_guard = r#"if SCHEDULER_HELD[cpu].load(Ordering::Relaxed) != 0 {
        crate::gpu::panic::park();
    }"#;
    let park = body.find(park_with_local_guard).expect(
        "an EL1 fault on the scheduler's owner CPU cannot return to idle with the guard stranded",
    );
    let try_lock = body.find("try_lock_scheduler()").expect("peer contention stays nonblocking");
    assert!(park < try_lock, "the owner CPU must park before the idle redirect");
}

/// Red and green legs for `scheduler_lock_acquisitions_are_irq_safe_by_shape`.
///
/// Round 1's review (B2) reinstated #790's producer twice against the shipped
/// ratchet and it stayed green both times, so the anti-vacuity evidence is not
/// left as a one-off worktree run recorded in prose: both probe shapes are legs
/// here, and each leg is asserted to move the census in the direction it
/// claims. A leg whose mutation does not change the source text fails on its
/// `assert_ne!` before it can pass vacuously.
///
/// Rounds 2 and 3 each reinstated it again through a further gap in the same
/// dominance arm, so each shape shown to launder an unmasked acquisition is a
/// permanent leg here: 21 legs and a control as of round 3, of which 7 legs are
/// those laundering shapes (2 from round 1, 2 from round 2, 3 from round 3).
#[test]
fn scheduler_lock_irq_shape_ratchet_is_not_vacuous() {
    let sources = rust_sources_below("kernel/src");
    const SCHEDULER_PATH: &str = "kernel/src/task/scheduler.rs";
    const PROBE_PATH: &str = "kernel/src/task/zz_probe_shape.rs";
    const REPAIRED: &str = "pub fn is_current_idle_thread() -> Option<bool> {\n    without_interrupts(|| {\n        if let Some(scheduler_lock) = try_lock_scheduler() {";
    const UNMASKED: &str = "pub fn is_current_idle_thread() -> Option<bool> {\n    {\n        if let Some(scheduler_lock) = try_lock_scheduler() {";

    // Control leg. Without a green baseline the red legs below would be worth
    // little: each could be reporting a failure the tree already had.
    assert!(
        scheduler_lock_irq_shape_failures(&sources).is_empty(),
        "baseline census is not green, so no red leg below proves anything"
    );

    let scheduler = source(&sources, SCHEDULER_PATH);
    assert!(
        scheduler.contains(REPAIRED),
        "the repaired mask anchor moved; re-derive these legs against the real body"
    );

    // Leg 1 -- R153/#790's producer, verbatim: an unmasked `try_lock_scheduler()`
    // reached on a thread-context path. The mask is removed outright.
    let bare = scheduler.replacen(REPAIRED, UNMASKED, 1);
    assert_ne!(bare, *scheduler, "leg 1 mutation anchor");
    let bare_sources = with_replaced_source(&sources, SCHEDULER_PATH, bare.clone());
    assert!(
        scheduler_lock_irq_shape_failures(&bare_sources)
            .iter()
            .any(|failure| failure.ends_with("::is_current_idle_thread")),
        "an unmasked scheduler try_lock on a thread-context path must redden"
    );

    // Legs 2 and 3 -- review round 1, finding B2. Both take leg 1 and try to
    // launder it past the deleted disable-with-no-later-enable arm: a dead
    // disable, then a realistic guarded early return whose mask a `Drop` guard
    // would restore, so no textual enable follows it anywhere in the body.
    for (leg, laundering) in [
        (
            "B2 probe (a), dead disable",
            "    if false { crate::arch_disable_interrupts(); }\n",
        ),
        (
            "B2 probe (b), guarded early-return disable",
            "    if cpu_count() == 0 { unsafe { crate::arch_disable_interrupts(); } return None; }\n",
        ),
    ] {
        let laundered_body = format!(
            "pub fn is_current_idle_thread() -> Option<bool> {{\n{laundering}    {{\n        if let Some(scheduler_lock) = try_lock_scheduler() {{"
        );
        let laundered = bare.replacen(UNMASKED, &laundered_body, 1);
        assert_ne!(laundered, bare, "{leg} mutation anchor");
        let laundered = with_replaced_source(&sources, SCHEDULER_PATH, laundered);
        assert!(
            scheduler_lock_irq_shape_failures(&laundered)
                .iter()
                .any(|failure| failure.ends_with("::is_current_idle_thread")),
            "{leg} must not launder an unmasked acquisition"
        );
    }

    // Leg 4 -- polarity. An `are_enabled()` read admits its FALSE arm only; an
    // acquisition in the interrupts-still-on arm is the defect itself.
    let wrong_polarity = with_synthetic_source(
        &sources,
        PROBE_PATH,
        "pub fn probe_wrong_polarity() {\n    let irqs_on = are_enabled();\n    if irqs_on {\n        let _guard = SCHEDULER.lock();\n    } else {\n    }\n}\n",
    );
    assert!(
        scheduler_lock_irq_shape_failures(&wrong_polarity)
            .iter()
            .any(|failure| failure.ends_with("::probe_wrong_polarity")),
        "the interrupts-enabled arm of an are_enabled read must not be admitted"
    );

    // Leg 5 -- the same read's false arm IS admitted, so leg 4 is not passing
    // for the wrong reason (a rule that matches no shape).
    let right_polarity = with_synthetic_source(
        &sources,
        PROBE_PATH,
        "pub fn probe_right_polarity() {\n    let irqs_on = are_enabled();\n    if irqs_on {\n    } else {\n        let _guard = SCHEDULER.lock();\n    }\n}\n",
    );
    assert!(
        scheduler_lock_irq_shape_failures(&right_polarity).is_empty(),
        "the interrupts-off arm of an are_enabled read must stay admitted"
    );

    // Leg 6 -- an enable inside an otherwise-admitted region costs the site its
    // admission, so a mask cannot be dropped part-way through the held window.
    let reopened = with_synthetic_source(
        &sources,
        PROBE_PATH,
        "pub fn probe_reopened_window() {\n    without_interrupts(|| {\n        crate::arch_enable_interrupts();\n        let _guard = SCHEDULER.lock();\n    })\n}\n",
    );
    assert!(
        scheduler_lock_irq_shape_failures(&reopened)
            .iter()
            .any(|failure| failure.ends_with("::probe_reopened_window")),
        "an enable inside the masked window must not stay admitted"
    );

    // Leg 7 -- the wrapper is what admits: the same body, mask restored, green.
    let wrapped = with_synthetic_source(
        &sources,
        PROBE_PATH,
        "pub fn probe_wrapped() {\n    without_interrupts(|| {\n        let _guard = SCHEDULER.lock();\n    })\n}\n",
    );
    assert!(
        scheduler_lock_irq_shape_failures(&wrapped).is_empty(),
        "a masked acquisition must stay admitted"
    );


    // Legs 8-13 -- the dominance arm, which the caller derivation leans on: the
    // two production shapes it admits must stay admitted, and the four it refuses
    // include the two the old positional search let through.
    for (leg, shape) in [
        (
            "dominating unsafe-block disable",
            "pub fn probe_dominating_disable() {\n    unsafe { crate::arch_disable_interrupts(); }\n    let _guard = SCHEDULER.lock();\n}\n",
        ),
        (
            "dominating straight-line disable",
            "pub fn probe_straight_line_disable() {\n    crate::arch_disable_interrupts();\n    let _guard = SCHEDULER.lock();\n}\n",
        ),
    ] {
        let admitted = with_synthetic_source(&sources, PROBE_PATH, shape);
        assert!(
            scheduler_lock_irq_shape_failures(&admitted).is_empty(),
            "{leg} must stay admitted"
        );
    }
    for (leg, shape, name) in [
        (
            "match-arm disable",
            "pub fn probe_match_arm_disable(kind: u8) {\n    match kind {\n        0 => { crate::arch_disable_interrupts(); }\n        _ => {}\n    }\n    let _guard = SCHEDULER.lock();\n}\n",
            "::probe_match_arm_disable",
        ),
        (
            "loop-body disable",
            "pub fn probe_loop_disable(count: u8) {\n    for _ in 0..count {\n        crate::arch_disable_interrupts();\n    }\n    let _guard = SCHEDULER.lock();\n}\n",
            "::probe_loop_disable",
        ),
        (
            "cfg-gated disable",
            "pub fn probe_cfg_gated_disable() {\n    #[cfg(target_arch = \"x86_64\")]\n    unsafe { crate::arch_disable_interrupts(); }\n    let _guard = SCHEDULER.lock();\n}\n",
            "::probe_cfg_gated_disable",
        ),
        (
            "disable then re-enable",
            "pub fn probe_reenabled_disable() {\n    crate::arch_disable_interrupts();\n    crate::arch_enable_interrupts();\n    let _guard = SCHEDULER.lock();\n}\n",
            "::probe_reenabled_disable",
        ),
    ] {
        let refused = with_synthetic_source(&sources, PROBE_PATH, shape);
        assert!(
            scheduler_lock_irq_shape_failures(&refused)
                .iter()
                .any(|failure| failure.ends_with(name)),
            "{leg} must not be admitted"
        );
    }

    // Leg 14 -- the primitive set is derived, not enumerated. A new helper that
    // holds the raw mutex joins it, and its unmasked thread-context caller
    // reddens through the reverse-call-graph derivation.
    let aliased = with_synthetic_source(
        &sources,
        PROBE_PATH,
        "pub fn probe_lock_alias() {\n    let _guard = SCHEDULER.lock();\n}\n\npub fn probe_alias_caller() {\n    probe_lock_alias();\n}\n",
    );
    let aliased_failures = scheduler_lock_irq_shape_failures(&aliased);
    for expected in ["::probe_lock_alias", "::probe_alias_caller"] {
        assert!(
            aliased_failures
                .iter()
                .any(|failure| failure.ends_with(expected)),
            "a derived primitive spelling must be censused: missing {expected}"
        );
    }

    // Leg 15 -- renaming the static away empties the primitive census. That must
    // fail rather than certify a tree the ratchet can no longer see.
    // The new name must not CONTAIN the old one: the primitive census matches
    // the raw text `SCHEDULER.lock()`, which `RENAMED_SCHEDULER.lock()` still
    // has as a substring -- a first draft of this leg failed for that reason.
    let renamed = scheduler
        .replace("SCHEDULER.lock()", "DISPATCH_TABLE.lock()")
        .replace("SCHEDULER.try_lock()", "DISPATCH_TABLE.try_lock()");
    assert_ne!(renamed, *scheduler, "primitive-rename mutation anchor");
    let renamed = with_replaced_source(&sources, SCHEDULER_PATH, renamed);
    assert!(
        scheduler_lock_irq_shape_failures(&renamed)
            .iter()
            .any(|failure| failure.contains("primitive census is empty")),
        "an empty primitive census must fail rather than pass vacuously"
    );

    // Legs 16-19 -- review rounds 2 and 3, finding B2 (second half).
    // `block_is_unconditional` used to admit any block whose immediately
    // preceding code byte was `}`, on the theory that it closes an
    // already-finished sibling statement. Each probe below puts that `}`
    // inside an if's OWN condition instead, so the disable is conditional
    // even though a `}` sits directly in front of its enclosing block.
    //
    // Legs 16 and 17 are round 2's probes: a `match` expression and an
    // `unsafe` block as the condition. Round 2 kept the arm and narrowed it
    // by resolving the introducer of the block that `}` closes. Legs 18 and
    // 19 are round 3's probes, which walked that narrowed arm back to green:
    // with `&&` between two `unsafe` blocks, and with an `if`/`else`
    // expression as the condition, the resolved introducer is not one of `if`,
    // `while`, `for`, `match`, so the still-conditional disable was admitted
    // again. The arm is deleted rather than narrowed a third time, and the
    // four shapes stay as legs so any future re-introduction of it reddens.
    for (leg, shape, name) in [
        (
            "match-as-condition disable",
            "pub fn probe_if_match_condition_disable(kind: u8) {\n    if match kind {\n        0 => true,\n        _ => false,\n    } {\n        crate::arch_disable_interrupts();\n    }\n    let _guard = SCHEDULER.lock();\n}\n",
            "::probe_if_match_condition_disable",
        ),
        (
            "unsafe-as-condition disable",
            "pub fn probe_if_unsafe_condition_disable(flag: bool) {\n    if unsafe { core::ptr::read_volatile(&flag) } {\n        crate::arch_disable_interrupts();\n    }\n    let _guard = SCHEDULER.lock();\n}\n",
            "::probe_if_unsafe_condition_disable",
        ),
        (
            "two unsafe conditions joined by &&, round 3 probe 3",
            "pub fn probe_if_and_unsafe_condition_disable(a: bool, b: bool) {\n    if unsafe { core::ptr::read_volatile(&a) } && unsafe { core::ptr::read_volatile(&b) } {\n        crate::arch_disable_interrupts();\n    }\n    let _guard = SCHEDULER.lock();\n}\n",
            "::probe_if_and_unsafe_condition_disable",
        ),
        (
            "if-else expression as condition, round 3 probe 4",
            "pub fn probe_if_else_condition_disable(flag: bool) {\n    if if flag { true } else { false } {\n        crate::arch_disable_interrupts();\n    }\n    let _guard = SCHEDULER.lock();\n}\n",
            "::probe_if_else_condition_disable",
        ),
    ] {
        let refused = with_synthetic_source(&sources, PROBE_PATH, shape);
        assert!(
            scheduler_lock_irq_shape_failures(&refused)
                .iter()
                .any(|failure| failure.ends_with(name)),
            "{leg} must not be admitted"
        );
    }

    // Leg 20 -- round 3's laundering applied to the real function rather than
    // to a synthetic probe. Leg 1's mask removal, then a disable whose
    // enclosing `if` condition ends in `}`: the exact walk-back the reviewer
    // used against round 2's narrowed arm, aimed at #790's own producer.
    // The mutated text is scanned, not compiled, so the two statics it reads
    // need to parse as shape and no more.
    let round3_laundering = "    if unsafe { core::ptr::read_volatile(&crate::FLAG_A) } && unsafe { core::ptr::read_volatile(&crate::FLAG_B) } { crate::arch_disable_interrupts(); }\n";
    let round3_body = format!(
        "pub fn is_current_idle_thread() -> Option<bool> {{\n{round3_laundering}    {{\n        if let Some(scheduler_lock) = try_lock_scheduler() {{"
    );
    let round3 = bare.replacen(UNMASKED, &round3_body, 1);
    assert_ne!(round3, bare, "leg 20 mutation anchor");
    let round3 = with_replaced_source(&sources, SCHEDULER_PATH, round3);
    assert!(
        scheduler_lock_irq_shape_failures(&round3)
            .iter()
            .any(|failure| failure.ends_with("::is_current_idle_thread")),
        "round 3's laundering must not admit an unmasked acquisition"
    );

    // Leg 21 -- review round 3, finding n1. Entry roots are path-qualified, so
    // a function that merely SHARES a name with an interrupt entry symbol does
    // not inherit its admission. `handle_irq` is the AArch64 vector table's own
    // IRQ entry; the same name in another module, holding the raw mutex with no
    // mask and no caller, must redden.
    let name_squatter = with_synthetic_source(
        &sources,
        PROBE_PATH,
        "pub fn handle_irq() {\n    let _guard = SCHEDULER.lock();\n}\n",
    );
    assert!(
        scheduler_lock_irq_shape_failures(&name_squatter)
            .iter()
            .any(|failure| failure.ends_with("::handle_irq")),
        "a function sharing an entry symbol name must not inherit its admission"
    );
}

/// The transitive callee closure of `roots` within one module.
///
/// R7's no-log/no-heap property must hold for everything `return_lease` reaches,
/// so the span is derived from the call graph rather than enumerated: a helper
/// added tomorrow is covered the day it is called.
fn transitively_called_functions(source: &str, roots: &[&str]) -> BTreeSet<String> {
    let bodies = module_function_bodies(source);
    let mut reached: BTreeSet<String> = BTreeSet::new();
    let mut pending: Vec<String> = roots.iter().map(|name| (*name).to_owned()).collect();
    while let Some(name) = pending.pop() {
        if !reached.insert(name.clone()) {
            continue;
        }
        for body in bodies.get(&name).into_iter().flatten() {
            let body_mask = code_mask(body);
            let body_bytes = body.as_bytes();
            for callee in bodies.keys() {
                if reached.contains(callee) {
                    continue;
                }
                let called = identifier_offsets(body, &body_mask, callee)
                    .into_iter()
                    .any(|offset| {
                        let mut cursor = offset + callee.len();
                        while cursor < body_bytes.len()
                            && (!body_mask[cursor] || body_bytes[cursor].is_ascii_whitespace())
                        {
                            cursor += 1;
                        }
                        body_bytes.get(cursor) == Some(&b'(')
                    });
                if called {
                    pending.push(callee.clone());
                }
            }
        }
    }
    reached
}

/// Code offsets for calls whose balanced argument subtree contains `needle`.
/// Matching the final identifier covers both `drop(...)` and qualified forms
/// such as `core::mem::drop({ ... })` without depending on their spelling.
fn call_sites_with_argument(source: &str, callee: &str, needle: &str) -> Vec<usize> {
    let mask = code_mask(source);
    let bytes = source.as_bytes();
    let mut matches = Vec::new();
    for offset in identifier_offsets(source, &mask, callee) {
        let mut open = offset + callee.len();
        while open < bytes.len() && (!mask[open] || bytes[open].is_ascii_whitespace()) {
            open += 1;
        }
        if bytes.get(open) != Some(&b'(') {
            continue;
        }
        let mut depth = 0usize;
        for close in open..bytes.len() {
            if !mask[close] {
                continue;
            }
            match bytes[close] {
                b'(' => depth += 1,
                b')' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        let argument = &source[open + 1..close];
                        let argument_mask = code_mask(argument);
                        if !code_offsets(argument, &argument_mask, needle).is_empty() {
                            matches.push(offset);
                        }
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    matches
}

fn enclosing_test_def<'a>(source: &'a str, mask: &[bool], offset: usize) -> Option<&'a str> {
    let start = code_offsets(source, mask, "TestDef {")
        .into_iter()
        .filter(|start| *start <= offset)
        .next_back()?;
    let block = braced_block(source, mask, start)?;
    (offset < start + block.len()).then_some(block)
}

fn function_span(source: &str, name: &str) -> std::ops::Range<usize> {
    let body = function_body(source, name);
    let start = body.as_ptr() as usize - source.as_ptr() as usize;
    start..start + body.len()
}

fn pattern_binding_identifiers(pattern: &str) -> BTreeSet<String> {
    let mask = code_mask(pattern);
    let bytes = pattern.as_bytes();
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut brace_depth = 0usize;
    let mut pattern_end = pattern.len();
    for index in 0..bytes.len() {
        if !mask[index] {
            continue;
        }
        match bytes[index] {
            b'(' => paren_depth += 1,
            b')' => paren_depth = paren_depth.saturating_sub(1),
            b'[' => bracket_depth += 1,
            b']' => bracket_depth = bracket_depth.saturating_sub(1),
            b'{' => brace_depth += 1,
            b'}' => brace_depth = brace_depth.saturating_sub(1),
            b':' if paren_depth == 0
                && bracket_depth == 0
                && brace_depth == 0
                && bytes.get(index.wrapping_sub(1)) != Some(&b':')
                && bytes.get(index + 1) != Some(&b':') =>
            {
                pattern_end = index;
                break;
            }
            _ => {}
        }
    }

    let pattern = &pattern[..pattern_end];
    let mask = &mask[..pattern_end];
    let bytes = pattern.as_bytes();
    let mut bindings = BTreeSet::new();
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        if !mask[cursor] || !(bytes[cursor] == b'_' || bytes[cursor].is_ascii_alphabetic()) {
            cursor += 1;
            continue;
        }
        let start = cursor;
        cursor += 1;
        while cursor < bytes.len() && identifier_byte(bytes[cursor]) {
            cursor += 1;
        }
        let candidate = &pattern[start..cursor];
        if matches!(
            candidate,
            "_" | "let"
                | "if"
                | "match"
                | "mut"
                | "ref"
                | "Some"
                | "None"
                | "Ok"
                | "Err"
                | "self"
                | "Self"
                | "super"
                | "crate"
                | "true"
                | "false"
        ) || candidate
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_uppercase)
        {
            continue;
        }

        let previous = (0..start)
            .rev()
            .find(|index| mask[*index] && !bytes[*index].is_ascii_whitespace());
        let next = (cursor..bytes.len())
            .find(|index| mask[*index] && !bytes[*index].is_ascii_whitespace());
        let path_segment = previous.is_some_and(|index| {
            bytes[index] == b':'
                && index
                    .checked_sub(1)
                    .is_some_and(|before| mask[before] && bytes[before] == b':')
        }) || next.is_some_and(|index| {
            bytes[index] == b':'
                && bytes
                    .get(index + 1)
                    .is_some_and(|byte| *byte == b':' && mask[index + 1])
        });
        let field_label = next.is_some_and(|index| {
            bytes[index] == b':'
                && bytes
                    .get(index + 1)
                    .is_none_or(|byte| *byte != b':' || !mask[index + 1])
        });
        if !path_segment && !field_label {
            bindings.insert(candidate.to_owned());
        }
    }
    bindings
}

/// The `]` closing the `[` at `open`, honouring nesting.
fn matching_bracket(bytes: &[u8], mask: &[bool], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for index in open..bytes.len() {
        if !mask.get(index).copied().unwrap_or(false) {
            continue;
        }
        match bytes[index] {
            b'[' => depth += 1,
            b']' => {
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

/// Blanks every index/slice suffix applied to `alias`, so an indexed element
/// reads as the alias itself.
///
/// `free_list[0]`, `free_list[..]` and `free_list[0..1]` are the same physical
/// free-list storage as `free_list`: exporting one of them
/// (`core::mem::replace(&mut free_list[0], frame)`) publishes a frame into the
/// reuse pool exactly as exporting the alias does. Blanking the subscript also
/// removes any alias occurrence *inside* the subscript, leaving the single
/// occurrence `direct_alias_expression` requires.
fn strip_index_suffixes(expression: &str, alias: &str) -> String {
    let mask = code_mask(expression);
    let bytes = expression.as_bytes();
    let mut stripped = bytes.to_vec();
    for offset in identifier_offsets(expression, &mask, alias) {
        let mut cursor = offset + alias.len();
        loop {
            while cursor < bytes.len() && (!mask[cursor] || bytes[cursor].is_ascii_whitespace()) {
                cursor += 1;
            }
            if bytes.get(cursor) != Some(&b'[') {
                break;
            }
            let Some(close) = matching_bracket(bytes, &mask, cursor) else {
                break;
            };
            for byte in &mut stripped[cursor..=close] {
                *byte = b' ';
            }
            cursor = close + 1;
        }
    }
    String::from_utf8(stripped).expect("blanked spans are whole bracket groups")
}

/// The identifier immediately left of `offset`, ignoring trivia.
fn preceding_identifier(source: &str, mask: &[bool], offset: usize) -> Option<String> {
    let bytes = source.as_bytes();
    let mut cursor = offset;
    loop {
        cursor = cursor.checked_sub(1)?;
        if mask[cursor] && !bytes[cursor].is_ascii_whitespace() {
            break;
        }
    }
    if !identifier_byte(bytes[cursor]) {
        return None;
    }
    let end = cursor + 1;
    while cursor > 0 && identifier_byte(bytes[cursor - 1]) {
        cursor -= 1;
    }
    Some(source[cursor..end].to_owned())
}

/// The `;` that ends the statement starting at `from`, traversing balanced
/// bracket groups so a block-valued initializer stays inside the statement.
fn statement_end(source: &str, mask: &[bool], from: usize) -> usize {
    let bytes = source.as_bytes();
    let mut depth = 0usize;
    for index in from..bytes.len() {
        if !mask[index] {
            continue;
        }
        match bytes[index] {
            b'{' | b'(' | b'[' => depth += 1,
            b'}' | b')' | b']' => depth = depth.saturating_sub(1),
            b';' if depth == 0 => return index,
            _ => {}
        }
    }
    bytes.len()
}

fn direct_alias_expression(expression: &str, alias: &str) -> bool {
    let mask = code_mask(expression);
    let alias_offsets = identifier_offsets(expression, &mask, alias);
    if alias_offsets.len() != 1 {
        return false;
    }
    let alias_offset = alias_offsets[0];
    let mut cursor = 0usize;
    while cursor < expression.len() {
        if !mask[cursor] || expression.as_bytes()[cursor].is_ascii_whitespace() {
            cursor += 1;
            continue;
        }
        if cursor == alias_offset {
            cursor += alias.len();
            continue;
        }
        if ["mut", "ref"].iter().any(|modifier| {
            expression[cursor..].starts_with(modifier)
                && identifier_offsets(expression, &mask, modifier).contains(&cursor)
        }) {
            cursor += if expression[cursor..].starts_with("mut") {
                "mut".len()
            } else {
                "ref".len()
            };
            continue;
        }
        if matches!(expression.as_bytes()[cursor], b'&' | b'*' | b'(' | b')') {
            cursor += 1;
            continue;
        }
        return false;
    }
    true
}

fn expression_derives_alias(expression: &str, aliases: &BTreeSet<String>) -> bool {
    let mask = code_mask(expression);
    aliases.iter().any(|alias| {
        !identifier_offsets(expression, &mask, alias).is_empty()
            && (direct_alias_expression(expression, alias)
                || ["try_lock", ".lock", "&mut", "as_mut"]
                    .iter()
                    .any(|capability| !code_offsets(expression, &mask, capability).is_empty()))
    })
}

fn aliases_derived_from_free_frames(body: &str) -> BTreeSet<String> {
    let mask = code_mask(body);
    let bytes = body.as_bytes();
    let mut aliases = BTreeSet::from(["FREE_FRAMES".to_owned()]);
    let mut changed = true;
    while changed {
        changed = false;
        for let_offset in identifier_offsets(body, &mask, "let") {
            // `if let` / `while let` bind from a scrutinee that ends at the block
            // brace. A plain `let` may initialise from a block expression
            // (`let dest = if cond { &mut spare } else { &mut free_list };`),
            // whose braces belong to the initializer and must be traversed
            // rather than treated as the statement terminator.
            let binds_from_scrutinee = preceding_identifier(body, &mask, let_offset)
                .is_some_and(|keyword| keyword == "if" || keyword == "while");
            let end = if binds_from_scrutinee {
                (let_offset..bytes.len())
                    .find(|index| mask[*index] && matches!(bytes[*index], b';' | b'{'))
                    .unwrap_or(bytes.len())
            } else {
                statement_end(body, &mask, let_offset)
            };
            let Some(equals) =
                (let_offset..end).find(|index| mask[*index] && bytes[*index] == b'=')
            else {
                continue;
            };
            let rhs = &body[equals + 1..end];
            if !expression_derives_alias(rhs, &aliases) {
                continue;
            }
            let lhs = &body[let_offset + 3..equals];
            for binding in pattern_binding_identifiers(lhs) {
                changed |= aliases.insert(binding);
            }
        }
        for match_offset in identifier_offsets(body, &mask, "match") {
            let Some(open) =
                (match_offset..bytes.len()).find(|index| mask[*index] && bytes[*index] == b'{')
            else {
                continue;
            };
            let expression = &body[match_offset + "match".len()..open];
            if !expression_derives_alias(expression, &aliases) {
                continue;
            }

            let mut depth = 1usize;
            let close = ((open + 1)..bytes.len()).find(|index| {
                if !mask[*index] {
                    return false;
                }
                match bytes[*index] {
                    b'{' => depth += 1,
                    b'}' => depth -= 1,
                    _ => {}
                }
                depth == 0
            });
            let Some(close) = close else {
                continue;
            };
            let arms = &body[open + 1..close];
            let arms_mask = code_mask(arms);
            for arrow in code_offsets(arms, &arms_mask, "=>") {
                let mut paren_depth = 0usize;
                let mut bracket_depth = 0usize;
                let mut brace_depth = 0usize;
                let mut pattern_start = 0usize;
                for index in 0..arrow {
                    if !arms_mask[index] {
                        continue;
                    }
                    match arms.as_bytes()[index] {
                        b'(' => paren_depth += 1,
                        b')' => paren_depth = paren_depth.saturating_sub(1),
                        b'[' => bracket_depth += 1,
                        b']' => bracket_depth = bracket_depth.saturating_sub(1),
                        b'{' => brace_depth += 1,
                        b'}' => brace_depth = brace_depth.saturating_sub(1),
                        b',' if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 => {
                            pattern_start = index + 1;
                        }
                        _ => {}
                    }
                }
                let pattern = &arms[pattern_start..arrow];
                for binding in pattern_binding_identifiers(pattern) {
                    changed |= aliases.insert(binding);
                }
            }
        }
        // A closure handed the free list binds it to its parameters: a closure
        // passed to `with_free_frames`, or to a method called on an alias
        // (`free_list.and_then(|list| ...)`), or a `let`-bound closure that is
        // used there or called with an alias argument (`reserve(&mut list)`).
        for (params, start, name) in closure_literals(body, &mask) {
            let mut sites = vec![start];
            if let Some(name) = &name {
                sites.extend(identifier_offsets(body, &mask, name).into_iter().filter(|offset| {
                    *offset > start && !preceded_by_byte(body, &mask, *offset, b'.')
                }));
            }
            let receives = sites.iter().any(|&site| {
                call_hands_over_free_list(body, &mask, site, &aliases)
                    || name.as_ref().is_some_and(|name| {
                        site != start && called_with_alias(body, &mask, site + name.len(), &aliases)
                    })
            });
            if receives {
                for binding in params {
                    changed |= aliases.insert(binding);
                }
            }
        }
    }
    aliases
}

/// Whether the code byte before `offset`, ignoring trivia, is `byte`.
fn preceded_by_byte(source: &str, mask: &[bool], offset: usize, byte: u8) -> bool {
    let bytes = source.as_bytes();
    (0..offset)
        .rev()
        .find(|index| mask[*index] && !bytes[*index].is_ascii_whitespace())
        .is_some_and(|index| bytes[index] == byte)
}

/// Every closure literal in `body`: its parameter bindings, the offset of its
/// opening `|`, and the name it is bound to by `let NAME = |...|`, if any. A
/// `|` opens a closure when the code before it is `(`, `,`, an assignment `=`
/// or `move`; after an operand it is a bitwise or.
fn closure_literals(body: &str, mask: &[bool]) -> Vec<(BTreeSet<String>, usize, Option<String>)> {
    let bytes = body.as_bytes();
    let mut closures = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        if !mask[index] || bytes[index] != b'|' {
            index += 1;
            continue;
        }
        let previous = (0..index)
            .rev()
            .find(|before| mask[*before] && !bytes[*before].is_ascii_whitespace());
        let assignment = previous.is_some_and(|before| {
            bytes[before] == b'='
                && !before.checked_sub(1).is_some_and(|operator| {
                    mask[operator] && b"=!<>|&^+-*/%".contains(&bytes[operator])
                })
        });
        let opens = previous.is_some_and(|before| matches!(bytes[before], b'(' | b','))
            || assignment
            || preceding_identifier(body, mask, index).is_some_and(|word| word == "move");
        if !opens {
            index += 1;
            continue;
        }
        let close = if bytes.get(index + 1) == Some(&b'|') {
            index + 1
        } else {
            match ((index + 1)..bytes.len()).find(|after| mask[*after] && bytes[*after] == b'|') {
                Some(close) => close,
                None => break,
            }
        };
        let mut params = BTreeSet::new();
        let mut depth = 0usize;
        let mut param_start = index + 1;
        for cursor in (index + 1)..=close {
            let separator = cursor == close || mask[cursor] && bytes[cursor] == b',' && depth == 0;
            if separator {
                params.extend(pattern_binding_identifiers(&body[param_start..cursor]));
                param_start = cursor + 1;
            } else if mask[cursor] {
                match bytes[cursor] {
                    b'(' | b'[' | b'<' => depth += 1,
                    b')' | b']' | b'>' => depth = depth.saturating_sub(1),
                    _ => {}
                }
            }
        }
        let name = if assignment {
            previous.and_then(|equals| preceding_identifier(body, mask, equals))
        } else {
            None
        };
        closures.push((params, index, name));
        index = close + 1;
    }
    closures
}

/// Whether the call whose argument list encloses `site` hands the free list
/// over: a call of `with_free_frames` or `try_with_free_frames`, or a method
/// called on an alias.
fn call_hands_over_free_list(
    body: &str,
    mask: &[bool],
    site: usize,
    aliases: &BTreeSet<String>,
) -> bool {
    let bytes = body.as_bytes();
    let mut depth = 0usize;
    let mut open = None;
    for index in (0..site).rev() {
        if !mask[index] {
            continue;
        }
        match bytes[index] {
            b')' | b']' | b'}' => depth += 1,
            b'(' | b'[' | b'{' if depth > 0 => depth -= 1,
            b'(' => {
                open = Some(index);
                break;
            }
            b'[' | b'{' => break,
            b';' if depth == 0 => break,
            _ => {}
        }
    }
    let Some(open) = open else {
        return false;
    };
    let Some(callee) = preceding_identifier(body, mask, open) else {
        return false;
    };
    if callee == "with_free_frames" || callee == "try_with_free_frames" {
        return true;
    }
    let Some(callee_start) = (0..open)
        .rev()
        .find(|index| mask[*index] && !bytes[*index].is_ascii_whitespace())
        .map(|end| end + 1 - callee.len())
    else {
        return false;
    };
    let Some(dot) = (0..callee_start)
        .rev()
        .find(|index| mask[*index] && !bytes[*index].is_ascii_whitespace())
        .filter(|dot| bytes[*dot] == b'.')
    else {
        return false;
    };
    preceding_identifier(body, mask, dot).is_some_and(|receiver| aliases.contains(&receiver))
}

/// Whether the code at `after` opens a call argument list naming an alias.
fn called_with_alias(body: &str, mask: &[bool], after: usize, aliases: &BTreeSet<String>) -> bool {
    let bytes = body.as_bytes();
    let Some(open) = (after..bytes.len())
        .find(|index| mask[*index] && !bytes[*index].is_ascii_whitespace())
        .filter(|open| bytes[*open] == b'(')
    else {
        return false;
    };
    let mut depth = 0usize;
    let Some(close) = (open..bytes.len()).find(|index| {
        if !mask[*index] {
            return false;
        }
        match bytes[*index] {
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        depth == 0
    }) else {
        return false;
    };
    let arguments = &body[open + 1..close];
    let arguments_mask = code_mask(arguments);
    aliases
        .iter()
        .any(|alias| !identifier_offsets(arguments, &arguments_mask, alias).is_empty())
}

fn alias_method_calls(body: &str) -> Vec<String> {
    fn skip_trivia(bytes: &[u8], mask: &[bool], cursor: &mut usize) {
        while bytes
            .get(*cursor)
            .is_some_and(|byte| byte.is_ascii_whitespace())
            || mask.get(*cursor).is_some_and(|code| !*code)
        {
            *cursor += 1;
        }
    }

    let mask = code_mask(body);
    let bytes = body.as_bytes();
    let aliases = aliases_derived_from_free_frames(body);
    let mut calls = Vec::new();
    for alias in aliases {
        for offset in identifier_offsets(body, &mask, &alias) {
            let mut cursor = offset + alias.len();
            loop {
                skip_trivia(bytes, &mask, &mut cursor);
                // A closing paren, an index and a slice all leave the walk on the
                // same physical storage: `(free_list)`, `free_list[0]` and
                // `free_list[..]` are the alias, so a method called on any of them
                // is a method called on the alias.
                while mask.get(cursor).copied().unwrap_or(false)
                    && matches!(bytes.get(cursor), Some(&b')') | Some(&b'['))
                {
                    if bytes[cursor] == b')' {
                        cursor += 1;
                    } else if let Some(close) = matching_bracket(bytes, &mask, cursor) {
                        cursor = close + 1;
                    } else {
                        break;
                    }
                    skip_trivia(bytes, &mask, &mut cursor);
                }
                if bytes.get(cursor) != Some(&b'.') || !mask[cursor] {
                    break;
                }
                cursor += 1;
                skip_trivia(bytes, &mask, &mut cursor);
                let name_start = cursor;
                while bytes.get(cursor).is_some_and(|byte| identifier_byte(*byte)) {
                    cursor += 1;
                }
                if cursor == name_start {
                    break;
                }
                let name = body[name_start..cursor].to_owned();
                skip_trivia(bytes, &mask, &mut cursor);
                if bytes.get(cursor) != Some(&b'(') || !mask[cursor] {
                    break;
                }
                calls.push(name);
                let mut depth = 0usize;
                let mut close = None;
                for index in cursor..bytes.len() {
                    if !mask[index] {
                        continue;
                    }
                    match bytes[index] {
                        b'(' => depth += 1,
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                close = Some(index);
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                let Some(argument_end) = close else {
                    break;
                };
                cursor = argument_end + 1;
            }
        }
    }
    calls
}

fn alias_argument_exports(body: &str) -> Vec<String> {
    fn matching_close(bytes: &[u8], mask: &[bool], open: usize) -> Option<usize> {
        let mut depth = 0usize;
        for index in open..bytes.len() {
            if !mask[index] {
                continue;
            }
            match bytes[index] {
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

    fn call_name_before(body: &str, mask: &[bool], open: usize) -> Option<String> {
        let bytes = body.as_bytes();
        let mut cursor = open;
        while cursor > 0 {
            cursor -= 1;
            if mask[cursor] && !bytes[cursor].is_ascii_whitespace() {
                break;
            }
        }
        if bytes.get(cursor) == Some(&b'!') {
            cursor = cursor.checked_sub(1)?;
            while !mask[cursor] || bytes[cursor].is_ascii_whitespace() {
                cursor = cursor.checked_sub(1)?;
            }
        }
        if !identifier_byte(*bytes.get(cursor)?) {
            return None;
        }
        let end = cursor + 1;
        while cursor > 0 && identifier_byte(bytes[cursor - 1]) {
            cursor -= 1;
        }
        let name = &body[cursor..end];
        (!matches!(name, "if" | "while" | "for" | "match" | "return")).then(|| name.to_owned())
    }

    let mask = code_mask(body);
    let bytes = body.as_bytes();
    let aliases = aliases_derived_from_free_frames(body);
    let mut exports = Vec::new();
    for alias in aliases {
        for offset in identifier_offsets(body, &mask, &alias) {
            let mut opens = Vec::new();
            for open in code_offsets(&body[..offset], &mask[..offset], "(") {
                if matching_close(bytes, &mask, open).is_some_and(|close| close > offset) {
                    opens.push(open);
                }
            }
            for open in opens.into_iter().rev() {
                let Some(call_name) = call_name_before(body, &mask, open) else {
                    continue;
                };
                let close = matching_close(bytes, &mask, open).expect("enclosing call close");
                let mut after_close = close + 1;
                while bytes
                    .get(after_close)
                    .is_some_and(|byte| !mask[after_close] || byte.is_ascii_whitespace())
                {
                    after_close += 1;
                }
                if bytes.get(after_close) == Some(&b'=')
                    && bytes.get(after_close + 1) != Some(&b'=')
                {
                    continue;
                }
                let mut depth = 0usize;
                let mut argument_start = open + 1;
                let mut argument = None;
                for index in open + 1..=close {
                    if !mask[index] {
                        continue;
                    }
                    match bytes[index] {
                        b'(' | b'[' | b'{' => depth += 1,
                        b')' | b']' | b'}' if depth > 0 => depth -= 1,
                        b',' | b')' if depth == 0 => {
                            if (argument_start..index).contains(&offset) {
                                argument = Some(&body[argument_start..index]);
                                break;
                            }
                            argument_start = index + 1;
                        }
                        _ => {}
                    }
                }
                if argument.is_some_and(|argument| {
                    direct_alias_expression(&strip_index_suffixes(argument, &alias), &alias)
                }) {
                    exports.push(call_name);
                    break;
                }
            }
        }
    }
    exports
}

/// Assignments whose left-hand side is rooted at a free-list alias.
///
/// `alias_method_calls` and `alias_argument_exports` only see calls; an index
/// or deref store (`alias[i] = frame`, `*alias = other`) publishes a frame into
/// the reuse pool without any method and without any ledger transition, which
/// is precisely the physical-return bypass R1 forbids. Every such write is
/// reported by its left-hand side so the failure names the offending store.
fn alias_write_targets(body: &str) -> Vec<String> {
    let mask = code_mask(body);
    let bytes = body.as_bytes();
    let aliases = aliases_derived_from_free_frames(body);
    let mut writes = Vec::new();
    for index in 0..bytes.len() {
        if !mask[index] || bytes[index] != b'=' {
            continue;
        }
        // `==` and `=>` are not stores.
        if bytes
            .get(index + 1)
            .is_some_and(|byte| matches!(byte, b'=' | b'>') && mask[index + 1])
        {
            continue;
        }
        // `==`/`!=`/`<=`/`>=` are comparisons; `<<=`/`>>=` are stores.
        let previous = index.checked_sub(1).map(|before| bytes[before]);
        if matches!(previous, Some(b'=' | b'!' | b'<' | b'>')) {
            let two_back = index.checked_sub(2).map(|before| bytes[before]);
            let shift_assign = matches!(
                (previous, two_back),
                (Some(b'<'), Some(b'<')) | (Some(b'>'), Some(b'>'))
            );
            if !shift_assign {
                continue;
            }
        }
        let start = (0..index)
            .rev()
            .find(|offset| mask[*offset] && matches!(bytes[*offset], b';' | b'{' | b'}'))
            .map(|offset| offset + 1)
            .unwrap_or(0);
        let lhs = &body[start..index];
        let lhs_mask = &mask[start..index];
        // A `let` anywhere left of the `=` makes this a binding, not a store;
        // bindings are already followed by `aliases_derived_from_free_frames`.
        if !identifier_offsets(lhs, lhs_mask, "let").is_empty() {
            continue;
        }
        if aliases
            .iter()
            .any(|alias| !identifier_offsets(lhs, lhs_mask, alias).is_empty())
        {
            writes.push(lhs.split_whitespace().collect::<Vec<_>>().join(" "));
        }
    }
    writes
}

fn function_body<'a>(source: &'a str, name: &str) -> &'a str {
    let plain_marker = format!("fn {name}(");
    let generic_marker = format!("fn {name}<");
    let mask = code_mask(source);
    let start = [
        code_offsets(source, &mask, &plain_marker)
            .into_iter()
            .next(),
        code_offsets(source, &mask, &generic_marker)
            .into_iter()
            .next(),
    ]
    .into_iter()
    .flatten()
    .min()
    .unwrap_or_else(|| panic!("missing function {name}"));
    let bytes = source.as_bytes();
    let mut line_comment = false;
    let mut block_comment_depth = 0usize;
    let mut string = false;
    let mut character = false;
    let mut raw_string_hashes = None;
    let mut escaped = false;
    let mut depth = 0usize;
    let mut open = None;
    let mut index = start;
    while index < bytes.len() {
        let byte = bytes[index];

        if line_comment {
            if byte == b'\n' {
                line_comment = false;
            }
            index += 1;
            continue;
        }
        if block_comment_depth != 0 {
            if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
                block_comment_depth += 1;
                index += 2;
            } else if byte == b'*' && bytes.get(index + 1) == Some(&b'/') {
                block_comment_depth -= 1;
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if let Some(hashes) = raw_string_hashes {
            if byte == b'"'
                && bytes
                    .get(index + 1..index + 1 + hashes)
                    .is_some_and(|suffix| suffix.iter().all(|byte| *byte == b'#'))
            {
                raw_string_hashes = None;
                index += hashes + 1;
            } else {
                index += 1;
            }
            continue;
        }
        if string || character {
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
            line_comment = true;
            index += 2;
            continue;
        }
        if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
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
                raw_string_hashes = Some(quote - index - 1);
                index = quote + 1;
                continue;
            }
        }
        if byte == b'"' {
            string = true;
            index += 1;
            continue;
        }
        if byte == b'\'' {
            let plain_char = bytes.get(index + 2) == Some(&b'\'');
            let escaped_char =
                bytes.get(index + 1) == Some(&b'\\') && bytes.get(index + 3) == Some(&b'\'');
            if plain_char || escaped_char {
                character = true;
                index += 1;
                continue;
            }
        }

        match byte {
            b'{' => {
                open.get_or_insert(index);
                depth += 1;
            }
            b'}' if open.is_some() => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..index + 1];
                }
            }
            _ => {}
        }
        index += 1;
    }
    panic!("unterminated function {name}")
}

// ---------------------------------------------------------------------------
// Structural anchors
//
// A ratchet site is named by `(repo-relative path, canonical item path)` plus an
// occurrence count -- never by a source line, so reflowing or moving code inside
// a pinned function costs nothing while an added, removed or relocated site is
// still red. To re-verify that no line pin has crept back in, run from the repo
// root (expected output `0`):
//
//   tr '\n' ' ' < tests/teardown_structure.rs | grep -coE '\(&str, *usize[,)]|"(kernel|docker|docs|libs|xtask)/[^"]*" *, *[0-9]+|\.lines\(\) *\.(nth|enumerate)\(|\.filter\([^)]*b.\\n.[^)]*\) *\.count\(\)'
// The last alternative catches offset-to-line-number conversion by filtering
// newline bytes and counting them.
// ---------------------------------------------------------------------------

/// (repo-relative path, canonical item path).
type Anchor = (String, String);

/// Every anchor holding at least one match, with its match count.
type Census = BTreeMap<Anchor, usize>;

/// The first code byte at or after `from`, skipping trivia.
fn next_code(source: &str, mask: &[bool], from: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    (from..bytes.len()).find(|index| mask[*index] && !bytes[*index].is_ascii_whitespace())
}

/// The last code byte before `before`, skipping trivia.
fn previous_code(source: &str, mask: &[bool], before: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    (0..before)
        .rev()
        .find(|index| mask[*index] && !bytes[*index].is_ascii_whitespace())
}

/// Whether the token immediately before `offset`, modulo trivia, is `keyword`.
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

/// Whether the code text at `from`, modulo trivia, begins with `expected`.
fn code_follows(source: &str, mask: &[bool], from: usize, expected: &str) -> bool {
    let bytes = source.as_bytes();
    let mut cursor = from;
    for wanted in expected.bytes() {
        let Some(next) = next_code(source, mask, cursor) else {
            return false;
        };
        if bytes[next] != wanted {
            return false;
        }
        cursor = next + 1;
    }
    true
}

/// The `)` closing the `(` at `open`, honouring nesting.
fn matching_paren(source: &str, mask: &[bool], open: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut depth = 0usize;
    for index in open..bytes.len() {
        if !mask[index] {
            continue;
        }
        match bytes[index] {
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

/// The `#[cfg(...)]` attributes decorating the item whose keyword sits at
/// `keyword`, in source order with whitespace and quotes removed, or `""` when
/// it has none. Keeping every attribute in the anchor makes `cfg`-split siblings
/// distinct items, so a call migrating between configurations is a key change.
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

/// The `impl` header text from its keyword to the body brace, comments removed,
/// whitespace collapsed and any `where` clause dropped.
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

/// How an item declared by `header` is named in an anchor: `fn NAME`,
/// `impl TYPE`, `impl TRAIT for TYPE`, `mod NAME`, `trait NAME` or
/// `struct NAME`, prefixed by its `#[cfg(...)]` attribute when it has one.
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

    // A `fn NAME` declaration wins over every other keyword in the same header,
    // so neither an `-> impl Iterator` return type nor a bare `fn()` pointer
    // parameter can rename the item.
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

/// Every `fn` / `impl` / `mod` / `trait` / `struct` block in the file, as
/// `(open brace offset, close brace offset, anchor segment)`.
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

/// Render each item span's complete path in one source-order sweep. Duplicate
/// renderings are marked so distinct items can never silently share an anchor.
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

/// The innermost item path containing `offset`. Empty at file top level.
fn item_path_at(spans: &[(usize, usize, String)], offset: usize) -> String {
    spans
        .iter()
        .filter(|(open, close, _)| *open <= offset && offset <= *close)
        .max_by_key(|(open, _, _)| *open)
        .map(|(_, _, path)| path.clone())
        .unwrap_or_default()
}

fn item_body_for_path<'a>(source: &'a str, path: &str) -> Option<&'a str> {
    let mask = code_mask(source);
    rendered_item_spans(&item_spans(source, &mask))
        .into_iter()
        .find(|(_, _, item)| item == path)
        .map(|(open, close, _)| &source[open..=close])
}

/// Every match of `matcher`, bucketed by enclosing item. A non-empty tag is
/// appended to the item path, so a matcher can put a payload (the abandon
/// reason) into the key instead of re-reading a pinned line.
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

/// Every match of `matcher`, bucketed by enclosing item.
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

/// Offsets of calls to `name`: the identifier followed, modulo trivia, by `(`.
/// The definition is excluded, so a validator never has to subtract it.
fn call_offsets(source: &str, mask: &[bool], name: &str) -> Vec<usize> {
    let bytes = source.as_bytes();
    identifier_offsets(source, mask, name)
        .into_iter()
        .filter(|offset| {
            next_code(source, mask, offset + name.len()).is_some_and(|open| bytes[open] == b'(')
                && !preceded_by_keyword(source, mask, *offset, "fn")
        })
        .collect()
}

fn call_is_immediately_preceded_by(
    source: &str,
    mask: &[bool],
    call_offset: usize,
    predecessor: &str,
) -> bool {
    let Some(predecessor_offset) = call_offsets(source, mask, predecessor)
        .into_iter()
        .filter(|offset| *offset < call_offset)
        .next_back()
    else {
        return false;
    };
    let Some(open) = next_code(source, mask, predecessor_offset + predecessor.len()) else {
        return false;
    };
    let Some(close) = matching_paren(source, mask, open) else {
        return false;
    };
    let Some(semicolon) = next_code(source, mask, close + 1) else {
        return false;
    };
    if source.as_bytes()[semicolon] != b';' {
        return false;
    }

    let separator = normalized_code(&source[semicolon + 1..call_offset]).replace(' ', "");
    separator
        .bytes()
        .all(|byte| byte == b':' || byte == b'_' || byte.is_ascii_alphanumeric())
}

/// Offsets of method calls `.name(`.
fn method_call_offsets(source: &str, mask: &[bool], name: &str) -> Vec<usize> {
    let bytes = source.as_bytes();
    identifier_offsets(source, mask, name)
        .into_iter()
        .filter(|offset| {
            next_code(source, mask, offset + name.len()).is_some_and(|open| bytes[open] == b'(')
                && previous_code(source, mask, *offset).is_some_and(|dot| {
                    bytes[dot] == b'.'
                        && !previous_code(source, mask, dot)
                            .is_some_and(|before| bytes[before] == b'.')
                })
        })
        .collect()
}

/// Lexical class ratchet: direct `.lock()` calls on named statics in `Drop`
/// bodies, one level deep. It intentionally does not follow the call graph, so
/// a destructor that calls a helper which locks remains outside this analysis.
fn validate_drop_static_locks_are_irq_safe(
    sources: &[(String, String)],
) -> Result<(), Vec<String>> {
    let declarations: Vec<_> = sources
        .iter()
        .map(|(path, source)| (path, static_declaration_types(source)))
        .collect();
    let mut locked_statics = BTreeSet::new();

    for (path, source) in sources {
        let mask = code_mask(source);
        let spans = rendered_item_spans(&item_spans(source, &mask));
        for lock_offset in method_call_offsets(source, &mask, "lock") {
            let item = item_path_at(&spans, lock_offset);
            if !item.contains("impl Drop for ") || !item.ends_with("::fn drop") {
                continue;
            }
            let Some(dot) = previous_code(source, &mask, lock_offset) else {
                continue;
            };
            if source.as_bytes()[dot] != b'.' {
                continue;
            }
            let Some(static_name) = preceding_identifier(source, &mask, dot) else {
                continue;
            };
            let named_static_shape = static_name.bytes().any(|byte| byte.is_ascii_uppercase())
                && static_name
                    .bytes()
                    .all(|byte| byte == b'_' || byte.is_ascii_uppercase() || byte.is_ascii_digit());
            if !named_static_shape {
                continue;
            }

            let local_types = static_declaration_types(source);
            let declared_types: Vec<_> = match local_types.get(&static_name) {
                Some(local) => local.clone(),
                None => declarations
                    .iter()
                    .flat_map(|(_, module)| {
                        module.get(&static_name).into_iter().flatten().cloned()
                    })
                    .collect(),
            };
            if declared_types.is_empty() {
                locked_statics.insert((
                    path.clone(),
                    item.clone(),
                    static_name,
                    "<unresolved static type>".to_owned(),
                ));
                continue;
            }
            for declared_type in declared_types {
                locked_statics.insert((
                    path.clone(),
                    item.clone(),
                    static_name.clone(),
                    declared_type,
                ));
            }
        }
    }

    let failures: Vec<_> = locked_statics
        .into_iter()
        .filter_map(|(path, item, static_name, declared_type)| {
            (!irqsave_wrapper_type(&declared_type)).then(|| {
                format!(
                    "{path}: {item} locks {static_name}, declared as non-irqsave {declared_type}"
                )
            })
        })
        .collect();
    failures.is_empty().then_some(()).ok_or(failures)
}

/// Assignment sites for one field identifier, excluding comparisons. This is
/// spelling-independent with respect to the receiver (`thread.field`,
/// `candidate.field`, and so on) and comment/string aware through `mask`.
fn assignment_offsets(source: &str, mask: &[bool], identifier: &str) -> Vec<usize> {
    let bytes = source.as_bytes();
    identifier_offsets(source, mask, identifier)
        .into_iter()
        .filter(|offset| {
            let Some(operator) = next_code(source, mask, offset + identifier.len()) else {
                return false;
            };
            if bytes[operator] == b'=' {
                return next_code(source, mask, operator + 1)
                    .is_none_or(|next| bytes[next] != b'=');
            }
            matches!(bytes[operator], b'+' | b'-' | b'*' | b'/' | b'%' | b'&' | b'|' | b'^')
                && next_code(source, mask, operator + 1)
                    .is_some_and(|equals| bytes[equals] == b'=')
        })
        .collect()
}

/// `(fn keyword offset, body brace offset)` for the definition whose name spans
/// `offset..end`, or `None` when that identifier is not a definition name or the
/// definition has no body. The body brace is found at paren/bracket depth zero,
/// so an array type in the signature (`[u64; 32]`) is not read as a bodyless
/// declaration.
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

/// `(fn keyword offset, body brace offset)` for every `fn NAME` definition that
/// has a body. A census anchors on the brace, so a definition is named by the
/// item path that already includes the definition itself.
fn definition_offsets(source: &str, mask: &[bool], name: &str) -> Vec<(usize, usize)> {
    identifier_offsets(source, mask, name)
        .into_iter()
        .filter_map(|offset| definition_span(source, mask, offset, offset + name.len()))
        .collect()
}

/// The same, for every definition whose name *begins* with `prefix`. A family
/// pinned by prefix stays sensitive to a newly named member such as
/// `block_current_probe`, which an exact-name list cannot see at all.
fn definition_prefix_offsets(source: &str, mask: &[bool], prefix: &str) -> Vec<(usize, usize)> {
    let bytes = source.as_bytes();
    code_offsets(source, mask, prefix)
        .into_iter()
        .filter(|offset| {
            !offset
                .checked_sub(1)
                .and_then(|before| bytes.get(before))
                .is_some_and(|byte| identifier_byte(*byte))
        })
        .filter_map(|offset| {
            let mut end = offset + prefix.len();
            while bytes.get(end).is_some_and(|byte| identifier_byte(*byte)) {
                end += 1;
            }
            definition_span(source, mask, offset, end)
        })
        .collect()
}

fn expected_census(anchors: &[(&str, &str, usize)]) -> Census {
    let mut census = Census::new();
    for (path, item, count) in anchors {
        let anchor = ((*path).to_owned(), (*item).to_owned());
        assert!(
            census.insert(anchor, *count).is_none(),
            "duplicate census anchor {path} :: {item}; the two entries would otherwise sum into one allowance"
        );
    }
    census
}

/// Every divergence between the observed and the pinned census, never just the
/// first: a legitimate kernel change is re-anchored in one pass.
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

/// Accumulate a census-carrying outcome under `label` instead of failing on the
/// first divergence, so one run reports every anchor that needs re-pinning.
fn record(failures: &mut Vec<String>, label: &str, outcome: Result<(), Vec<String>>) {
    if let Err(details) = outcome {
        failures.push(label.to_owned());
        failures.extend(details.into_iter().map(|detail| format!("    {detail}")));
    }
}

/// Accumulate an outcome that carries no diff detail of its own.
fn record_unit(failures: &mut Vec<String>, label: &str, outcome: Result<(), ()>) {
    if outcome.is_err() {
        failures.push(label.to_owned());
    }
}

/// Accumulate a boolean structural condition under `label`.
fn check(failures: &mut Vec<String>, label: &str, holds: bool) {
    if !holds {
        failures.push(label.to_owned());
    }
}

fn typed_u64_constant_definition_offsets(
    source: &str,
    mask: &[bool],
    name: &str,
) -> Vec<usize> {
    identifier_offsets(source, mask, name)
        .into_iter()
        .filter(|offset| {
            preceded_by_keyword(source, mask, *offset, "const")
                && code_follows(source, mask, offset + name.len(), ":u64=")
        })
        .collect()
}

/// Every integer constant definition whose dynamically discovered name contains
/// both INIT and PID and whose value has the literal init-PID shape.
fn hardcoded_init_pid_constant_offsets(source: &str, mask: &[bool]) -> Vec<usize> {
    let bytes = source.as_bytes();
    identifier_offsets(source, mask, "const")
        .into_iter()
        .filter_map(|offset| {
            let name_start = next_code(source, mask, offset + "const".len())?;
            let mut name_end = name_start;
            while bytes
                .get(name_end)
                .is_some_and(|byte| identifier_byte(*byte) && mask[name_end])
            {
                name_end += 1;
            }
            let name = &source[name_start..name_end];
            (name.contains("INIT")
                && name.contains("PID")
                && (code_follows(source, mask, name_end, ":u64=1;")
                    || code_follows(source, mask, name_end, ":usize=1;")))
            .then_some(offset)
        })
        .collect()
}

fn method_comparison_offsets(
    source: &str,
    mask: &[bool],
    method: &str,
    literal: &str,
) -> Vec<usize> {
    let bytes = source.as_bytes();
    identifier_offsets(source, mask, method)
        .into_iter()
        .filter(|offset| {
            previous_code(source, mask, *offset).is_some_and(|dot| bytes[dot] == b'.')
                && (code_follows(
                    source,
                    mask,
                    offset + method.len(),
                    &format!("()=={literal}"),
                ) || code_follows(
                    source,
                    mask,
                    offset + method.len(),
                    &format!("()!={literal}"),
                ))
        })
        .collect()
}

fn direct_init_pid_comparison_offsets(source: &str, mask: &[bool]) -> Vec<usize> {
    let mut offsets = method_comparison_offsets(source, mask, "as_u64", "1");
    offsets.extend(method_comparison_offsets(source, mask, "raw", "1"));
    offsets.extend(
        identifier_offsets(source, mask, "ProcessId")
            .into_iter()
            .filter(|offset| {
                code_follows(source, mask, offset + "ProcessId".len(), "::new(1)")
            }),
    );
    offsets.sort_unstable();
    offsets
}

fn self_field_assignment_offsets(source: &str, mask: &[bool], field: &str) -> Vec<usize> {
    let bytes = source.as_bytes();
    assignment_offsets(source, mask, field)
        .into_iter()
        .filter(|offset| {
            previous_code(source, mask, *offset).is_some_and(|dot| {
                bytes[dot] == b'.'
                    && preceding_identifier(source, mask, dot).as_deref() == Some("self")
            })
        })
        .collect()
}

/// Struct literal sites for `name`, excluding the struct item, its impl block,
/// and `let Type { .. }` destructuring patterns.
fn struct_literal_offsets(source: &str, mask: &[bool], name: &str) -> Vec<usize> {
    identifier_offsets(source, mask, name)
        .into_iter()
        .filter(|offset| code_follows(source, mask, offset + name.len(), "{"))
        .filter(|offset| {
            !["struct", "impl", "let"]
                .iter()
                .any(|keyword| preceded_by_keyword(source, mask, *offset, keyword))
        })
        .collect()
}

fn struct_item_header_and_body<'a>(source: &'a str, name: &str) -> Option<(&'a str, &'a str)> {
    let mask = code_mask(source);
    let definitions: Vec<_> = identifier_offsets(source, &mask, name)
        .into_iter()
        .filter(|offset| preceded_by_keyword(source, &mask, *offset, "struct"))
        .collect();
    let name_offset = *definitions.as_slice().first()?;
    if definitions.len() != 1 {
        return None;
    }
    let keyword_end = previous_code(source, &mask, name_offset)?;
    let keyword_start = keyword_end + 1 - "struct".len();
    let body = braced_block(source, &mask, keyword_start)?;
    let open = keyword_start
        + body
            .find('{')
            .expect("struct item returned by braced_block has an opening brace");
    let header_start = source[..keyword_start]
        .rfind(|character| matches!(character, ';' | '}'))
        .map_or(0, |delimiter| delimiter + 1);
    Some((&source[header_start..open], body))
}

fn derive_carries(header: &str, trait_name: &str) -> bool {
    let mask = code_mask(header);
    let bytes = header.as_bytes();
    code_offsets(header, &mask, "#[derive")
        .into_iter()
        .any(|offset| {
            let Some(open) = (offset..bytes.len()).find(|index| mask[*index] && bytes[*index] == b'[')
            else {
                return false;
            };
            let Some(close) = matching_bracket(bytes, &mask, open) else {
                return false;
            };
            let attribute = &header[open..=close];
            !identifier_offsets(attribute, &code_mask(attribute), trait_name).is_empty()
        })
}

fn impl_has_public_new(source: &str, type_name: &str) -> bool {
    let mask = code_mask(source);
    rendered_item_spans(&item_spans(source, &mask))
        .into_iter()
        .filter(|(_, _, path)| path == &format!("impl {type_name}"))
        .any(|(open, close, _)| {
            let body = &source[open..=close];
            let body_mask = code_mask(body);
            identifier_offsets(body, &body_mask, "pub")
                .into_iter()
                .any(|offset| {
                    code_follows(body, &body_mask, offset, "pubfnnew(")
                        || code_follows(body, &body_mask, offset, "pubfnnew<")
                })
        })
}

fn constant_item_with_attributes<'a>(source: &'a str, name: &str) -> Option<&'a str> {
    let mask = code_mask(source);
    let definitions = typed_u64_constant_definition_offsets(source, &mask, name);
    let offset = *definitions.as_slice().first()?;
    if definitions.len() != 1 {
        return None;
    }
    let start = source[..offset]
        .rfind(|character| matches!(character, ';' | '}'))
        .map_or(0, |delimiter| delimiter + 1);
    let end = statement_end(source, &mask, offset);
    (end < source.len()).then(|| &source[start..=end])
}

fn validate_hardcoded_init_pid_constants(
    sources: &[(String, String)],
) -> Result<(), Vec<String>> {
    validate_census(
        &census(sources, hardcoded_init_pid_constant_offsets),
        HARDCODED_INIT_PID_CONSTANTS,
    )
}

fn validate_direct_init_pid_comparisons(
    sources: &[(String, String)],
) -> Result<(), Vec<String>> {
    validate_census(
        &census(sources, direct_init_pid_comparison_offsets),
        DIRECT_INIT_PID_COMPARISONS,
    )
}

fn validate_init_designation_authority(
    sources: &[(String, String)],
) -> Result<(), Vec<String>> {
    let mut failures = Vec::new();
    record(
        &mut failures,
        "designated_init field declaration census changed",
        validate_census(
            &census(sources, |source, mask| {
                identifier_offsets(source, mask, "designated_init")
                    .into_iter()
                    .filter(|offset| {
                        code_follows(
                            source,
                            mask,
                            offset + "designated_init".len(),
                            ":Option<ProcessId>,",
                        )
                    })
                    .collect()
            }),
            DESIGNATED_INIT_FIELD_DECLARATIONS,
        ),
    );
    record(
        &mut failures,
        "designated_init writer census changed",
        validate_census(
            &census(sources, |source, mask| {
                self_field_assignment_offsets(source, mask, "designated_init")
            }),
            DESIGNATED_INIT_WRITES,
        ),
    );
    record(
        &mut failures,
        "InitDesignationTicket construction census changed",
        validate_census(
            &census(sources, |source, mask| {
                struct_literal_offsets(source, mask, "InitDesignationTicket")
            }),
            INIT_DESIGNATION_TICKET_CONSTRUCTIONS,
        ),
    );
    record(
        &mut failures,
        "InitPublication construction census changed",
        validate_census(
            &census(sources, |source, mask| {
                struct_literal_offsets(source, mask, "InitPublication")
            }),
            INIT_PUBLICATION_CONSTRUCTIONS,
        ),
    );

    let manager = source(sources, "kernel/src/process/manager.rs");
    for type_name in ["InitDesignationTicket", "InitPublication"] {
        match struct_item_header_and_body(manager, type_name) {
            Some((header, body)) => {
                check(
                    &mut failures,
                    &format!("{type_name} derives Clone or Copy"),
                    !derive_carries(header, "Clone") && !derive_carries(header, "Copy"),
                );
                let fields = block_statements(body).expect("struct item body");
                check(
                    &mut failures,
                    &format!("{type_name} has a public field"),
                    identifier_offsets(fields, &code_mask(fields), "pub").is_empty(),
                );
            }
            None => failures.push(format!("{type_name} struct item is not unique")),
        }
        check(
            &mut failures,
            &format!("{type_name} gained a public new constructor"),
            !impl_has_public_new(manager, type_name),
        );
    }
    failures.is_empty().then_some(()).ok_or(failures)
}

/// The map methods that can neither add nor drop a process row (`get_mut` hands out a mutable row,
/// never a mutable row *set*). Anything NOT on this list is treated as a row-set mutation, so an
/// unfamiliar method is red until it is pinned: the defect this census exists for was a second
/// `self.processes.remove(` site, on `hold_init_publication`'s error path, that no census could see.
///
/// P6a delta: the three `ProcessRowMap` predicates join the list. They are keyed
/// *reads* by construction — each one is a `get`/`get_mut` plus a tombstone
/// filter, and `keyed_row_lookups_go_through_the_tombstone_predicates` pins
/// their bodies to exactly that — so admitting them here leaves this census
/// measuring what it has always measured: mutations of the row *set*.
const PROCESS_ROW_MAP_READERS: &[&str] = &[
    "get",
    "get_mut",
    "live_row",
    "reaper_ancestor",
    "live_row_mut",
    "row_including_tombstones_mut",
    "iter",
    "iter_mut",
    "keys",
    "values",
    "values_mut",
    "len",
    "is_empty",
    "contains_key",
    "range",
    "first_key_value",
    "last_key_value",
];

fn process_row_map_mutation_offsets(source: &str, mask: &[bool]) -> Vec<(usize, String)> {
    let bytes = source.as_bytes();
    identifier_offsets(source, mask, "processes")
        .into_iter()
        .filter_map(|offset| {
            let receiver_dot = previous_code(source, mask, offset)?;
            if bytes[receiver_dot] != b'.'
                || preceding_identifier(source, mask, receiver_dot).as_deref() != Some("self")
            {
                return None;
            }

            let Some(method_dot) = next_code(source, mask, offset + "processes".len()) else {
                return Some((offset, "raw-binding".to_owned()));
            };
            if bytes[method_dot] != b'.' {
                return Some((offset, "raw-binding".to_owned()));
            }
            let Some(method_start) = next_code(source, mask, method_dot + 1) else {
                return Some((offset, "raw-binding".to_owned()));
            };
            if !identifier_byte(bytes[method_start]) {
                return Some((offset, "raw-binding".to_owned()));
            }
            let mut method_end = method_start;
            while method_end < bytes.len() && mask[method_end] && identifier_byte(bytes[method_end])
            {
                method_end += 1;
            }
            if !next_code(source, mask, method_end).is_some_and(|open| bytes[open] == b'(') {
                return Some((offset, "raw-binding".to_owned()));
            }
            let method = &source[method_start..method_end];
            (!PROCESS_ROW_MAP_READERS.contains(&method)).then(|| (offset, method.to_owned()))
        })
        .collect()
}

fn process_row_map_mutation_census(sources: &[(String, String)]) -> Census {
    census_tagged(sources, process_row_map_mutation_offsets)
}

fn process_row_map_field_is_private(manager: &str) -> bool {
    let Some((_header, body)) = struct_item_header_and_body(manager, "ProcessManager") else {
        return false;
    };
    let Some(fields) = block_statements(body) else {
        return false;
    };
    let mask = code_mask(fields);
    let declarations: Vec<_> = identifier_offsets(fields, &mask, "processes")
        .into_iter()
        .filter(|offset| {
            code_follows(
                fields,
                &mask,
                offset + "processes".len(),
                ":BTreeMap<ProcessId,Process>,",
            )
        })
        .collect();
    if declarations.len() != 1 {
        return false;
    }
    let declaration = declarations[0];
    let start = previous_code(fields, &mask, declaration)
        .and_then(|before| {
            (0..before)
                .rev()
                .find(|index| mask[*index] && fields.as_bytes()[*index] == b',')
        })
        .map_or(0, |comma| comma + 1);
    identifier_offsets(
        &fields[start..declaration],
        &code_mask(&fields[start..declaration]),
        "pub",
    )
    .is_empty()
}

/// P6a's C9 census method, as code: `self` `.` `processes` `.` `get`|`get_mut`
/// `(`, walked token by token through trivia and comments so a rustfmt wrap
/// after `self` cannot hide a site. The tag carries the method, so a diff line
/// names the shape that reappeared rather than only its enclosing item.
fn raw_keyed_row_lookup_offsets(source: &str, mask: &[bool]) -> Vec<(usize, String)> {
    let bytes = source.as_bytes();
    identifier_offsets(source, mask, "processes")
        .into_iter()
        .filter_map(|offset| {
            let receiver_dot = previous_code(source, mask, offset)?;
            if bytes[receiver_dot] != b'.'
                || preceding_identifier(source, mask, receiver_dot).as_deref() != Some("self")
            {
                return None;
            }
            let method_dot = next_code(source, mask, offset + "processes".len())?;
            if bytes[method_dot] != b'.' {
                return None;
            }
            let method_start = next_code(source, mask, method_dot + 1)?;
            let mut method_end = method_start;
            while method_end < bytes.len()
                && mask[method_end]
                && identifier_byte(bytes[method_end])
            {
                method_end += 1;
            }
            let method = &source[method_start..method_end];
            if method != "get" && method != "get_mut" {
                return None;
            }
            next_code(source, mask, method_end)
                .is_some_and(|open| bytes[open] == b'(')
                .then(|| (offset, method.to_owned()))
        })
        .collect()
}

/// The body of one of the row map's predicates, addressed by its rendered item
/// path so the trait's body-less declaration cannot be mistaken for the impl.
fn predicate_body(manager: &str, name: &str) -> Option<String> {
    item_body_for_path(
        manager,
        &format!("impl ProcessRowMap for BTreeMap<ProcessId, Process>::fn {name}"),
    )
    .map(|body| normalized_code(body).replace(' ', ""))
}

fn raw_keyed_row_lookup_census(sources: &[(String, String)]) -> Census {
    census_tagged(sources, raw_keyed_row_lookup_offsets)
}

fn tombstone_visible_row_lookup_census(sources: &[(String, String)]) -> Census {
    census(sources, |source, mask| {
        method_call_offsets(source, mask, "row_including_tombstones_mut")
    })
}

fn row_state_mention_census(sources: &[(String, String)]) -> Census {
    census(sources, |source, mask| {
        let bytes = source.as_bytes();
        identifier_offsets(source, mask, "RowState")
            .into_iter()
            .filter(|offset| {
                next_code(source, mask, offset + "RowState".len())
                    .is_some_and(|colon| bytes[colon] == b':')
            })
            .collect()
    })
}

/// The invariant `ProcessManager::any_live_root_matches` rests on: a tombstone
/// still reports `is_terminated()`. Inverting it reintroduces the
/// retire-waits-for-row / row-waits-for-retire cycle the two-event join could
/// otherwise create, and the failure mode is quiet — a permanently resident row
/// plus a leaked page-table root. Pinned as source shape because the predicate is
/// derived, not stored: `is_terminated` must read the single `row_state()`
/// authority and admit BOTH terminated row states.
fn tombstone_reports_terminated(process_rs: &str) -> bool {
    normalized_code(function_body(process_rs, "is_terminated")).replace(' ', "")
        == "fnis_terminated(&self)->bool{matches!(self.row_state(),RowState::Zombie|RowState::Tombstone)}"
}

/// The other half of D-1: `row_state` is the sole producer, and it is the reap
/// claim — not a second stored state field — that separates a zombie from a
/// tombstone.
fn row_state_derives_tombstone_from_the_reap_claim(process_rs: &str) -> bool {
    normalized_code(function_body(process_rs, "row_state"))
        .replace(' ', "")
        .contains(
            "ProcessState::Terminated(_)=>matchself.reaped{None=>RowState::Zombie,Some(_)=>RowState::Tombstone,}",
        )
}

fn mutable_process_row_map_borrow_offsets(source: &str, mask: &[bool]) -> Vec<usize> {
    code_offsets(source, mask, "&")
        .into_iter()
        .filter(|offset| code_follows(source, mask, *offset, "&mutself.processes"))
        .collect()
}

fn definition_name_at(
    source: &str,
    mask: &[bool],
    definition: usize,
    body_brace: usize,
) -> Option<String> {
    let bytes = source.as_bytes();
    let name_start = next_code(source, mask, definition + "fn".len())?;
    let mut name_end = name_start;
    while name_end < body_brace && mask[name_end] && identifier_byte(bytes[name_end]) {
        name_end += 1;
    }
    (name_end > name_start).then(|| source[name_start..name_end].to_owned())
}

fn validate_init_builder_insert_terminality(manager: &str) -> Result<(), Vec<String>> {
    let mask = code_mask(manager);
    let roots: BTreeSet<String> = definition_prefix_offsets(manager, &mask, "create_init_process")
        .into_iter()
        .filter_map(|(definition, body_brace)| {
            definition_name_at(manager, &mask, definition, body_brace)
        })
        .collect();
    let root_refs: Vec<_> = roots.iter().map(String::as_str).collect();
    let reached = transitively_called_functions(manager, &root_refs);
    let bodies = module_function_bodies(manager);
    let mut builders = Vec::new();
    for name in reached {
        for body in bodies.get(&name).into_iter().flatten() {
            let body_mask = code_mask(body);
            if process_row_map_mutation_offsets(body, &body_mask)
                .iter()
                .any(|(_, method)| method == "insert")
            {
                builders.push((name.clone(), *body));
            }
        }
    }

    let mut failures = Vec::new();
    let builder_names: BTreeSet<_> = builders.iter().map(|(name, _)| name.as_str()).collect();
    check(
        &mut failures,
        "create_init_process call-graph resolved fewer than two row builders",
        builder_names.len() >= 2,
    );
    for (name, body) in builders {
        let body_mask = code_mask(body);
        let insertions: Vec<_> = process_row_map_mutation_offsets(body, &body_mask)
            .into_iter()
            .filter_map(|(offset, method)| (method == "insert").then_some(offset))
            .collect();
        check(
            &mut failures,
            &format!("init row builder {name} does not contain exactly one process-row insert"),
            insertions.len() == 1,
        );
        let Some(insert) = insertions.first().copied() else {
            continue;
        };
        let end = statement_end(body, &body_mask, insert);
        let Some(after) = body.get(end.saturating_add(1)..) else {
            failures.push(format!(
                "init row builder {name} insert statement is unterminated"
            ));
            continue;
        };
        let after_mask = code_mask(after);
        check(
            &mut failures,
            &format!("init row builder {name} has a `?` fallible step after row insertion"),
            code_offsets(after, &after_mask, "?").is_empty(),
        );
        check(
            &mut failures,
            &format!("init row builder {name} has `return Err` after row insertion"),
            identifier_offsets(after, &after_mask, "return")
                .into_iter()
                .all(|offset| !code_follows(after, &after_mask, offset, "returnErr(")),
        );
        check(
            &mut failures,
            &format!("init row builder {name} has `Err(` after row insertion"),
            call_offsets(after, &after_mask, "Err").is_empty(),
        );
        check(
            &mut failures,
            &format!("init row builder {name} has `.map_err(` after row insertion"),
            method_call_offsets(after, &after_mask, "map_err").is_empty(),
        );
        check(
            &mut failures,
            &format!("init row builder {name} mutates the process-row map after insertion"),
            process_row_map_mutation_offsets(after, &after_mask).is_empty(),
        );
    }
    failures.is_empty().then_some(()).ok_or(failures)
}

fn init_identity_mechanism_items<'a>(
    manager: &'a str,
) -> Result<BTreeMap<String, &'a str>, String> {
    const SPAN_ITEMS: [&str; 10] = [
        "struct InitDesignationTicket",
        "impl InitDesignationTicket",
        "struct InitPublication",
        "impl InitPublication",
        "impl ProcessManager::fn allocate_ordinary_pid",
        "impl ProcessManager::fn hold_init_publication",
        "impl ProcessManager::fn designated_init",
        "impl ProcessManager::fn designate_init",
        "impl ProcessManager::fn publish_init",
        "impl ProcessManager::fn reparent_children_to_init",
    ];

    let mut items = BTreeMap::new();
    for name in ["RESERVED_INIT_PID", "FIRST_ORDINARY_PID"] {
        let body = constant_item_with_attributes(manager, name)
            .ok_or_else(|| format!("missing or duplicate mechanism item const {name}"))?;
        items.insert(format!("const {name}"), body);
    }

    let mask = code_mask(manager);
    let spans = rendered_item_spans(&item_spans(manager, &mask));
    for expected in SPAN_ITEMS {
        let matching: Vec<_> = spans
            .iter()
            .filter(|(_, _, path)| path == expected)
            .collect();
        if matching.len() != 1 {
            return Err(format!(
                "mechanism item {expected} occurred {} times",
                matching.len()
            ));
        }
        let (open, close, _) = matching[0];
        items.insert(expected.to_owned(), &manager[*open..=*close]);
    }
    Ok(items)
}

fn validate_init_identity_mechanism_is_cfg_free(manager: &str) -> Result<(), Vec<String>> {
    let items = init_identity_mechanism_items(manager).map_err(|failure| vec![failure])?;
    let failures: Vec<_> = items
        .into_iter()
        .filter_map(|(name, body)| {
            (!code_offsets(body, &code_mask(body), "#[cfg").is_empty())
                .then(|| format!("{name} contains #[cfg"))
        })
        .collect();
    failures.is_empty().then_some(()).ok_or(failures)
}

#[test]
fn item_path_is_cfg_and_impl_scoped() {
    let fixture = r##"
#[cfg(target_arch = "x86_64")]
fn split() { needle(); }
#[cfg(target_arch = "aarch64")]
fn split() { needle(); needle(); }
#[cfg(feature = "boot_tests")]
#[cfg(target_arch = "aarch64")]
fn stacked() { needle(); }
impl Drop for Guard { fn drop(&mut self) { needle(); } }
impl Guard { fn drop_all(&mut self) { fn inner() { needle(); } } }
fn plain() { let _s = "needle()"; /* needle() */ }
"##;
    let sources = vec![("fixture.rs".to_owned(), fixture.to_owned())];
    let actual = census(&sources, |source, mask| {
        code_offsets(source, mask, "needle()")
    });

    assert_eq!(
        actual.get(&(
            "fixture.rs".to_owned(),
            "#[cfg(target_arch=x86_64)] fn split".to_owned(),
        )),
        Some(&1)
    );
    assert_eq!(
        actual.get(&(
            "fixture.rs".to_owned(),
            "#[cfg(target_arch=aarch64)] fn split".to_owned(),
        )),
        Some(&2)
    );
    assert_eq!(
        actual.get(&(
            "fixture.rs".to_owned(),
            "#[cfg(feature=boot_tests)] #[cfg(target_arch=aarch64)] fn stacked".to_owned(),
        )),
        Some(&1)
    );
    assert_eq!(
        actual.get(&(
            "fixture.rs".to_owned(),
            "impl Drop for Guard::fn drop".to_owned(),
        )),
        Some(&1)
    );
    assert_eq!(
        actual.get(&(
            "fixture.rs".to_owned(),
            "impl Guard::fn drop_all::fn inner".to_owned(),
        )),
        Some(&1)
    );
    assert!(!actual.contains_key(&("fixture.rs".to_owned(), "fn plain".to_owned())));
    let split_entries = actual
        .iter()
        .filter(|((_, item), _)| item.ends_with("fn split"))
        .collect::<Vec<_>>();
    assert_eq!(split_entries.len(), 2);
    assert_eq!(actual.len(), 5);

    let colliding_fixture = r#"
#[cfg(feature = "same")]
fn duplicate() { needle(); }
#[cfg(feature = "same")]
fn duplicate() { needle(); }
"#;
    let colliding_sources = vec![("collision.rs".to_owned(), colliding_fixture.to_owned())];
    let colliding = census(&colliding_sources, |source, mask| {
        code_offsets(source, mask, "needle()")
    });
    assert_eq!(
        colliding.get(&(
            "collision.rs".to_owned(),
            "#[cfg(feature=same)] fn duplicate [duplicate item path]".to_owned(),
        )),
        Some(&2)
    );
    assert!(!colliding.contains_key(&(
        "collision.rs".to_owned(),
        "#[cfg(feature=same)] fn duplicate".to_owned(),
    )));

    let array_signature = "pub fn block_current(saved: [u64; 32]) -> [u8; 4] { [0; 4] }\ntrait Requirement { fn block_current(); }";
    let array_sources = vec![("array.rs".to_owned(), array_signature.to_owned())];
    let definitions = census(&array_sources, |source, mask| {
        definition_offsets(source, mask, "block_current")
            .into_iter()
            .map(|(_, brace)| brace)
            .collect()
    });
    assert_eq!(
        definitions.get(&("array.rs".to_owned(), "fn block_current".to_owned())),
        Some(&1)
    );

    let family_signature = "pub fn block_current(saved: [u64; 32]) {}\npub fn block_current_probe(saved: [u64; 32]) {}\npub fn unblock_current() {}";
    let family_sources = vec![("family.rs".to_owned(), family_signature.to_owned())];
    let family = census(&family_sources, |source, mask| {
        definition_prefix_offsets(source, mask, "block_current")
            .into_iter()
            .map(|(_, brace)| brace)
            .collect()
    });
    assert_eq!(
        family.get(&("family.rs".to_owned(), "fn block_current".to_owned())),
        Some(&1)
    );
    assert_eq!(
        family.get(&("family.rs".to_owned(), "fn block_current_probe".to_owned())),
        Some(&1)
    );
    assert_eq!(family.len(), 2);

    let scheduler_locks = "SCHEDULER.lock(); GLOBAL_SCHEDULER.try_lock(); SCHEDULERX.lock();";
    let scheduler_mask = code_mask(scheduler_locks);
    let raw_locks = identifier_suffix_offsets(scheduler_locks, &scheduler_mask, "SCHEDULER")
        .into_iter()
        .filter(|offset| {
            code_follows(
                scheduler_locks,
                &scheduler_mask,
                offset + "SCHEDULER".len(),
                ".lock()",
            ) || code_follows(
                scheduler_locks,
                &scheduler_mask,
                offset + "SCHEDULER".len(),
                ".try_lock()",
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        raw_locks,
        vec![
            scheduler_locks
                .find("SCHEDULER.lock()")
                .expect("SCHEDULER.lock() occurrence"),
            scheduler_locks
                .rfind("SCHEDULER.try_lock()")
                .expect("GLOBAL_SCHEDULER.try_lock() occurrence"),
        ]
    );
}

#[test]
fn function_body_is_lexically_scoped_and_exactly_named() {
    let fixture = r##"
fn target_helper() { panic!("}") }
fn target() {
    let _ordinary = "}";
    let _raw = r#"}"#;
    let _character = '}';
    // }
    /* } */
    if true { }
}
fn later() {}
"##;
    let body = function_body(fixture, "target");
    assert!(body.starts_with("fn target()"));
    assert!(body.contains("if true { }"));
    assert!(!body.contains("target_helper"));
    assert!(!body.contains("fn later"));
}

#[test]
fn code_mask_reports_only_real_code_occurrences() {
    let fixture = r###"
let _string = "needle";
// needle
/* needle */
let _raw = r#"needle"#;
let _same_line = "needle"; let _real = needle();
"###;
    let mask = code_mask(fixture);
    assert_eq!(
        code_offsets(fixture, &mask, "needle"),
        vec![fixture.rfind("needle();").expect("real code occurrence")]
    );

    // The same allocation and length can hold different lexical code.
    let mut edited = String::from("// needle();");
    assert!(code_offsets(&edited, &code_mask(&edited), "needle").is_empty());
    edited.replace_range(..2, "  ");
    assert_eq!(code_offsets(&edited, &code_mask(&edited), "needle"), vec![3]);
    edited.replace_range(..2, "//");
    assert!(code_offsets(&edited, &code_mask(&edited), "needle").is_empty());

    let aliases = aliases_derived_from_free_frames(
        "if let Some(mut first) = FREE_FRAMES.try_lock() { let second = &mut *first; second.insert(0, frame); }",
    );
    assert!(aliases.contains("first"));
    assert!(aliases.contains("second"));
    let typed_aliases = aliases_derived_from_free_frames(
        "if let Some(mut first) = FREE_FRAMES.try_lock() { let list: &mut Vec<PhysFrame> = &mut first; list.insert(0, frame); }",
    );
    assert!(typed_aliases.contains("list"));
    assert!(!typed_aliases.contains("PhysFrame"));
    let destructured_aliases = aliases_derived_from_free_frames(
        "if let Some(mut first) = FREE_FRAMES.try_lock() { let (list, _): (&mut Vec<PhysFrame>, ()) = (&mut first, ()); list.insert(0, frame); }",
    );
    assert!(destructured_aliases.contains("list"));
    assert!(alias_method_calls(
        "if let Some(mut first) = FREE_FRAMES.try_lock() { let second = &mut *first; second.insert(0, frame); }"
    )
    .contains(&"insert".to_owned()));
    assert!(alias_method_calls(
        "match FREE_FRAMES.try_lock() { Some(mut renamed) => renamed.insert(0, frame), None => {} }"
    )
    .contains(&"insert".to_owned()));
    assert!(alias_method_calls(
        "if let Some(mut free) = FREE_FRAMES.try_lock() { (*free).insert(0, frame); }"
    )
    .contains(&"insert".to_owned()));
    assert_eq!(
        alias_argument_exports(
            "if let Some(mut free) = FREE_FRAMES.try_lock() { stash_frame(&mut free, frame); }"
        ),
        vec!["stash_frame"]
    );
    assert_eq!(
        alias_argument_exports(
            "if let Some(mut free) = FREE_FRAMES.try_lock() { Vec::insert(&mut free, 0, frame); }"
        ),
        vec!["insert"]
    );
    assert_eq!(
        alias_write_targets("if let Some(mut free) = FREE_FRAMES.try_lock() { free[0] = frame; }"),
        vec!["free[0]"]
    );
    assert_eq!(
        alias_write_targets(
            "if let Some(mut free) = FREE_FRAMES.try_lock() { *free = alloc::vec![frame]; }"
        ),
        vec!["*free"]
    );
}

#[rustfmt::skip]
const TERMINATE_CALLS: &[(&str, &str, usize)] = &[
    // A user context that cannot be restored takes the deferred SIGSEGV exit;
    // restore_userspace_thread_context no longer terminates the row itself.
    ("kernel/src/process/manager.rs", "impl ProcessManager::fn exit_process_locked", 1),
    ("kernel/src/signal/delivery.rs", "fn deliver_default_action", 2),
];
#[rustfmt::skip]
const TERMINATE_MINIMAL_CALLS: &[(&str, &str, usize)] = &[
    ("kernel/src/task/process_task.rs", "impl ProcessScheduler::fn thread_exit", 1),
    // P6a PR-2: the join oracle's fixture has to reach the real zombie state, so it terminates its rows through the production helper rather than storing `state` directly.
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn tombstone_join_oracle_test::fn stage_zombie", 1),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn clone_admission_oracle_test", 1),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn init_designation_oracle_test", 1),
];
#[rustfmt::skip]
const PRODUCTION_INIT_PID_SITES: &[(&str, &str, usize)] = &[];
#[rustfmt::skip]
const TEST_INIT_PID_SITES: &[(&str, &str, usize)] = &[
    ("kernel/src/test_userspace.rs", "fn test_minimal_userspace", 3),
];
#[rustfmt::skip]
const NEXT_PID_FETCH_ADD_SITES: &[(&str, &str, usize)] = &[
    ("kernel/src/process/manager.rs", "impl ProcessManager::fn allocate_ordinary_pid", 1),
];
#[rustfmt::skip]
const ALLOCATE_ORDINARY_PID_CALLS: &[(&str, &str, usize)] = &[
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=aarch64)] fn create_process", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=aarch64)] fn create_process_with_argv", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=x86_64)] fn create_process", 1),
    // #713: x86 spawn() gained its own PID allocator, mirroring aarch64's sibling row above.
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=x86_64)] fn create_process_with_argv", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=x86_64)] fn fork_process_with_context", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=x86_64)] fn fork_process_with_page_table", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::fn allocate_pid", 1),
    // #1360/#1361: both architectures' production fork allocates its child's PID
    // in the one shared begin_fork, before the parent's copy claim is taken.
    ("kernel/src/process/manager.rs", "impl ProcessManager::fn begin_fork", 1),
    // E1-13: spawn reserves its parent's children and the ready queue first,
    // then builds the child with a PID of its own rather than through
    // create_process_with_argv.
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=aarch64)] fn spawn_process", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=x86_64)] fn spawn_process", 1),
];
#[rustfmt::skip]
const INIT_PID_CONSTANT_DEFINITION: &[(&str, &str, usize)] = &[
    ("kernel/src/process/manager.rs", "", 1),
];
#[rustfmt::skip]
const HARDCODED_INIT_PID_CONSTANTS: &[(&str, &str, usize)] = &[
    ("kernel/src/process/manager.rs", "", 1),
];
#[rustfmt::skip]
const DIRECT_INIT_PID_COMPARISONS: &[(&str, &str, usize)] = &[
    ("kernel/src/test_userspace.rs", "fn test_minimal_userspace", 3),
];
#[rustfmt::skip]
const DESIGNATED_INIT_FIELD_DECLARATIONS: &[(&str, &str, usize)] = &[
    ("kernel/src/process/manager.rs", "struct ProcessManager", 1),
];
#[rustfmt::skip]
// P6a PR-2 re-derivation, per delta: the destructor's body moved out of
// `remove_process` and into `take_row_unconditionally`, which is now the single
// raw removal of a row from the map. The census keeps exactly the two writers it
// had — one row moved, none were added or dropped.
const DESIGNATED_INIT_WRITES: &[(&str, &str, usize)] = &[
    ("kernel/src/process/manager.rs", "impl ProcessManager::fn designate_init", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::fn take_row_unconditionally", 1),
];
#[rustfmt::skip]
const INIT_DESIGNATION_TICKET_CONSTRUCTIONS: &[(&str, &str, usize)] = &[
    ("kernel/src/process/manager.rs", "impl ProcessManager::fn hold_init_publication", 1),
];
#[rustfmt::skip]
const INIT_PUBLICATION_CONSTRUCTIONS: &[(&str, &str, usize)] = &[
    ("kernel/src/process/manager.rs", "impl ProcessManager::fn designate_init", 1),
];
#[rustfmt::skip]
const PROCESS_ROW_MAP_MUTATIONS: &[(&str, &str, usize)] = &[
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=aarch64)] fn build_process_with_argv_at => insert", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=aarch64)] fn complete_fork_aarch64 => insert", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=aarch64)] fn create_process => insert", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=x86_64)] fn build_process_at => insert", 1),
    // #713: x86 spawn() got its own construction path (build_process_at's
    // sibling for real argv), a distinct row-map insert.
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=x86_64)] fn build_process_with_argv_at => insert", 1),
    // #745: `complete_fork` lost its `feature = "testing"` gate and became a
    // production x86 row writer. The item PATH is what changed here — the cfg
    // string this census keys on lost its `feature=testing` term and became
    // `#[cfg(target_arch=x86_64)]`. The insert itself is the same single one it
    // had before (review round 2, m8: the entry was corrected in the fix commit
    // but this sentence still described it as testing-only).
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=x86_64)] fn complete_fork => insert", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=x86_64)] fn fork_process_with_context => insert", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::fn debug_processes => raw-binding", 1),
    // Ruling S2: an exec by a thread other than its process's first one moves
    // the thread's row to the process's ID once the join has removed the
    // leader's row.
    ("kernel/src/process/manager.rs", "impl ProcessManager::fn exec_take_over_group => insert", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::fn exec_take_over_group => remove", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::fn insert_process => insert", 1),
    // P6a PR-2, per delta: the raw removal moved from `remove_process` into the shared `take_row_unconditionally`; still exactly one removal of a row from the map.
    ("kernel/src/process/manager.rs", "impl ProcessManager::fn take_row_unconditionally => remove", 1),
];
/// P6a C1/C9. Raw keyed lookups of the process-row map — `self.processes.get(…)`
/// and `.get_mut(…)`. Every one of them was migrated onto the two tombstone
/// predicates (`live_row`/`live_row_mut`, and the deliberately-named
/// tombstone-visible `row_including_tombstones_mut`), so the census is EMPTY and
/// a re-introduced raw lookup is a `+` row wherever it appears.
///
/// The census walks `self` `.` `processes` `.` `get`|`get_mut` `(` through
/// trivia rather than matching a line, because rustfmt wraps the receiver AFTER
/// `self` (`self` ⏎ `.processes` ⏎ `.get_mut(&pid)`) at 20 of the sites that
/// stood here before P6a: a line-based `grep -c` saw 31 of them, not 53. The
/// same walk is what the PR body's count is derived from.
#[rustfmt::skip]
const RAW_KEYED_ROW_LOOKUPS: &[(&str, &str, usize)] = &[
];
/// P6a C1. Call sites of the tombstone-VISIBLE accessor. Exactly the two-event
/// join's own writers: everything else on the tree answers keyed lookups through
/// the tombstone-blind predicate. A live query moved onto this accessor is a `+`
/// row; a join writer moved off it is a `-` row.
#[rustfmt::skip]
const TOMBSTONE_VISIBLE_ROW_LOOKUPS: &[(&str, &str, usize)] = &[
    // P6a PR-2 re-derivation, per delta: PR-1's two bare writers became the
    // join's two arms, and the join's own removal predicate is the third — it
    // has to read the row it is about to remove, and that row is a tombstone by
    // definition. Nothing else on the tree may see one.
    ("kernel/src/process/manager.rs", "impl ProcessManager::fn reap_row", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::fn remove_row_joined", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::fn retire_row", 1),
];
/// P6a D-1. Every mention of the derived `RowState` authority, by enclosing item.
/// `row_state` is the only producer; the predicates below it are the only
/// consumers, and `is_terminated` must stay among them — see
/// `tombstone_row_state_is_the_single_authority`.
#[rustfmt::skip]
const ROW_STATE_MENTIONS: &[(&str, &str, usize)] = &[
    ("kernel/src/process/process.rs", "impl Process::fn is_terminated", 2),
    ("kernel/src/process/process.rs", "impl Process::fn is_tombstone", 1),
    ("kernel/src/process/process.rs", "impl Process::fn row_state", 3),
];
#[rustfmt::skip]
const QUARANTINE_CALLS: &[(&str, &str, usize)] = &[
    ("kernel/src/arch_impl/aarch64/exception.rs", "fn handle_sync_exception", 4),
    ("kernel/src/arch_impl/aarch64/exception.rs", "fn end_process_for_el0_fault", 1),
    ("kernel/src/syscall/signal.rs", "fn kill_process_now", 1),
];
#[rustfmt::skip]
const KERNEL_STACK_MUTATIONS: &[(&str, &str, usize)] = &[
    // Hand-written fork/clone transfers collapsed into `publish_to_scheduler`; this census keeps it the only ownership-moving API.
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=aarch64)] fn complete_fork_aarch64", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=x86_64)] fn complete_fork", 1),
    // E1-13: `publish_to_scheduler` and its fallible form finish through
    // `finish_publication`, which is where the allocation moves.
    ("kernel/src/task/thread.rs", "impl Thread::fn finish_publication", 1),
];
/// The four legitimate leaks convert owned vectors into static test-binary
/// slices; the non-empty companion proves the empty `Box::leak(Box::new(`
/// census can still see real `Box::leak(` sites.
#[rustfmt::skip]
const BOX_LEAK_CALLS: &[(&str, &str, usize)] = &[
    ("kernel/src/userspace_test.rs", "#[cfg(feature=testing)] fn get_test_binary_static", 4),
];
/// claim-lint:ok: the census below IS the enumeration -- 21 of 21 occurrences
/// across three classes, and a new one is a `+` row.
/// DEBT-4 (ii): every call site that reaches the unconditional row destructor,
/// occurrence-based and by enclosing item. Twenty-one occurrences across
/// three exempt classes. E1-13 removed the defensive teardown arms of x86
/// sys_spawn and sys_fork_with_parent_context: spawn_process and finish_fork
/// make the scheduler's copy of the child's main thread before they insert the
/// row, so no row is published without one. The two live reaps are absent by
/// construction, and an added one is a `+` row here.
#[rustfmt::skip]
const ROW_DESTRUCTOR_CALLS: &[(&str, &str, usize)] = &[
    // #1958 / S24: the ARM64 PTY ioctl oracle withdraws its unscheduled
    // fixture by the PID returned by its own creation call.
    ("kernel/src/test_framework/registry.rs", "fn test_arm64_pty_ioctl_path", 1),
    // Class 2 — creation-failure retire. Never reaped, never retired.
    ("kernel/src/process/manager.rs", "impl ProcessManager::fn hold_init_publication", 1),
    // Class 4 — the p1_row_epoch_gate harness. It must keep bumping ROW_REMOVAL_EPOCH or P1's parked-reclaimer `{row}` arm stops being driven.
    ("kernel/src/task/process_task.rs", "#[cfg(feature=boot_tests)] fn reclaim_progress_gate_test", 1),
    // Ruling S26: the busy-CPU reclaim oracle's CLONE_VM member and leader
    // (boot_tests; the module is gated in kernel/src/task/mod.rs).
    ("kernel/src/task/reclaim_busy_oracle.rs", "fn retire_through_exit_path", 1),
    // Class 3 — the twenty in-kernel oracle callers, nine enclosing items.
    // Ruling S2: the exec detach oracle's sibling, a thread's row, now leaves
    // through its own exit and the join, so its unowned-row helper is gone.
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(all(feature=boot_tests,target_arch=aarch64))] fn creating_dispatch_refusal_test::fn retire_and_remove_owned_row", 1),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(all(feature=boot_tests,target_arch=x86_64))] fn exec_supersede_cohort_test", 2),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn clone_admission_oracle_test::fn exit_and_remove_row", 1),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn exec_detach_oracle_test::fn retire_and_remove_owned_row", 1),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn fork_exit_defer_reclaim_pairing_test", 4),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn init_designation_oracle_test", 7),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn init_group_refusal_oracle_test", 2),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn kernel_stack_ownership_oracle_test::fn retire_and_remove_owned_row", 1),
];
/// The join's reap arm. `complete_wait` is the one wait4/waitid implementation
/// both arches dispatch to — that is DEBT-4 (ii)'s "on BOTH arches", and
/// deleting it is a `-` row. The other production reaper is the exit path's
/// reap of a row no wait will report: a thread's row, or a child whose parent
/// declines zombies (SIGCHLD ignored or SA_NOCLDWAIT).
#[rustfmt::skip]
const JOIN_REAP_ARM_CALLS: &[(&str, &str, usize)] = &[
    // Ruling S2: an exec by a thread other than its process's first one reaps
    // the retired leader's row, which no wait reports, as it takes it over.
    ("kernel/src/process/manager.rs", "impl ProcessManager::fn exec_take_over_group", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::fn reap_if_unwaited", 1),
    ("kernel/src/syscall/wait.rs", "fn complete_wait", 1),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn tombstone_join_oracle_test::fn reap", 1),
];
/// The join's retire arm: the retirement-complete point in the drain, and the
/// abandon path that ends a retirement obligation without one (condition C2(c)).
#[rustfmt::skip]
const JOIN_RETIRE_ARM_CALLS: &[(&str, &str, usize)] = &[
    ("kernel/src/task/process_task.rs", "fn reclaim_deferred_process_resources_for_pass", 1),
    ("kernel/src/task/process_task.rs", "fn settle_abandoned_retirement", 1),
    // DEV-320: an address space retired at its own exit (or the roots an
    // exec superseded) with no deferral settles its receipt here.
    ("kernel/src/task/process_task.rs", "fn retire_now_or_queue", 1),
];
#[rustfmt::skip]
const RECLAIM_ENQUEUE_CALLS: &[(&str, &str, usize)] = &[
    // #1958 / S24: the ARM64 PTY ioctl oracle withdraws its unscheduled
    // fixture by the PID returned by its own creation call.
    ("kernel/src/test_framework/registry.rs", "fn test_arm64_pty_ioctl_path", 1),
    ("kernel/src/process/mod.rs", "fn exit_process_and_retire", 1),
    ("kernel/src/process/mod.rs", "impl Drop for RetirementReceipt::fn drop", 1),
    // The roots an exec superseded (`defer_superseded_roots`), queued by the
    // exec system calls once PM is released, into room they reserved before
    // the commit (`enqueue_reserved_process_reclaim`, E1-13), and by the
    // exec-detach oracle's fixture execs the same way.
    ("kernel/src/arch_impl/aarch64/syscall_entry.rs", "fn sys_exec_aarch64", 1),
    // DEV-338(2)c: both x86 exec arms hand the superseded roots to one
    // helper, which retires them in the exec or queues what it cannot.
    ("kernel/src/syscall/handlers.rs", "#[cfg(target_arch=x86_64)] fn retire_superseded_roots", 1),
    ("kernel/src/task/process_task.rs", "impl ProcessScheduler::fn thread_exit", 1),
    // DEV-320: what an own-exit retirement could not finish, queued once PM
    // is released.
    ("kernel/src/task/process_task.rs", "fn retire_own_space", 1),
    ("kernel/src/task/process_task.rs", "#[cfg(feature=boot_tests)] fn reclaim_progress_gate_test", 2),
    // Ruling S26: the busy-CPU reclaim oracle (boot_tests; module gated in
    // kernel/src/task/mod.rs) retires its two fixture rows through the exit
    // path's calls.
    ("kernel/src/task/reclaim_busy_oracle.rs", "fn retire_through_exit_path", 1),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn fork_exit_defer_reclaim_pairing_test", 1),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(all(feature=boot_tests,target_arch=x86_64))] fn exec_supersede_cohort_test", 1),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn exec_detach_oracle_test::fn retire_and_remove_owned_row", 1),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn exec_detach_oracle_test::fn queue_superseded", 1),
    // The kernel-stack ownership oracle now retires its owned fixture row through the same deferred-reclaim helper shape as the existing oracles.
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn kernel_stack_ownership_oracle_test::fn retire_and_remove_owned_row", 1),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(all(feature=boot_tests,target_arch=aarch64))] fn creating_dispatch_refusal_test::fn retire_and_remove_owned_row", 1),
    // P6a PR-2, condition C4. This census is the ratchet the condition asks for:
    // every producer of a retirement receipt is named here, so a future site that
    // enqueues a *second* reclaim naming a pid that already has one is a `+` row
    // rather than a silent early removal. The join oracle enqueues one receipt per
    // fixture row, one per join arm.
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn tombstone_join_oracle_test", 2),
];
#[rustfmt::skip]
const EXIT_PROCESS_AND_RETIRE_CALLS: &[(&str, &str, usize)] = &[
    ("kernel/src/arch_impl/aarch64/exception.rs", "fn handle_sync_exception", 4),
    // #511: x86's user #PF and #GP no longer exit the process in exception
    // context; they queue the deferred SIGSEGV exit the fault-exit kernel
    // thread runs.
    ("kernel/src/process/mod.rs", "fn exit_process_by_pid", 1),
    ("kernel/src/arch_impl/aarch64/exception.rs", "fn end_process_for_el0_fault", 1),
    ("kernel/src/syscall/signal.rs", "fn kill_process_now", 1),
];
#[rustfmt::skip]
const EXIT_PROCESS_LOCKED_CALLS: &[(&str, &str, usize)] = &[
    ("kernel/src/process/mod.rs", "fn exit_process_and_retire", 1),
];
#[rustfmt::skip]
const EXIT_PROCESS_BY_PID_CALLS: &[(&str, &str, usize)] = &[
    ("kernel/src/process/mod.rs", "#[cfg(feature=boot_tests)] fn exit_process_for_teardown_test", 1),
    ("kernel/src/process/mod.rs", "fn exit_current", 1),
];
#[rustfmt::skip]
const EXIT_PROCESS_FOR_TEARDOWN_TEST_CALLS: &[(&str, &str, usize)] = &[
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn fork_exit_defer_reclaim_pairing_test", 1),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(all(feature=boot_tests,target_arch=x86_64))] fn exec_supersede_cohort_test", 1),
    // Ruling S2: the exec detach oracle ends a sibling thread and then the
    // leader through the real exit path in each of its two bodies.
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn exec_detach_oracle_test", 2),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn clone_admission_oracle_test::fn exit_and_remove_row", 1),
];
#[rustfmt::skip]
const BLOCKING_PRIMITIVES: &[(&str, &str, usize)] = &[
    // The #647 repair splits the generic block into two published contracts over
    // one shared body: the plain block, and the syscall-context variant that
    // publishes `blocked_in_syscall` its callers used to write themselves. The
    // shared body is the single place the publication and the ready-queue
    // departure happen together.
    ("kernel/src/task/scheduler.rs", "impl Scheduler::#[cfg(feature=boot_tests)] fn block_current_departure_gate", 1),
    ("kernel/src/task/scheduler.rs", "#[cfg(feature=boot_tests)] fn block_current_departure_gate_test", 1),
    // The core-proof harness's departure probe. Same shape as the departure
    // gate above and registered on the same footing: it plants a queue entry,
    // calls the real primitive, and restores. It is a family member rather than
    // a caller — the caller rule exempts the family because the family owns the
    // departure — and it carries a `block_current` name to say so.
    ("kernel/src/task/scheduler.rs", "#[cfg(feature=coreproof)] fn block_current_coreproof_probe", 1),
    ("kernel/src/task/scheduler.rs", "impl Scheduler::fn block_current", 1),
    ("kernel/src/task/scheduler.rs", "impl Scheduler::fn block_current_in_syscall", 1),
    ("kernel/src/task/scheduler.rs", "impl Scheduler::fn block_current_inner", 1),
    ("kernel/src/task/scheduler.rs", "impl Scheduler::fn block_current_for_child_exit", 1),
    ("kernel/src/task/scheduler.rs", "impl Scheduler::fn block_current_for_compositor", 1),
    ("kernel/src/task/scheduler.rs", "impl Scheduler::fn block_current_for_io", 1),
    ("kernel/src/task/scheduler.rs", "impl Scheduler::fn block_current_for_io_publish", 1),
    ("kernel/src/task/scheduler.rs", "impl Scheduler::fn block_current_for_io_with_timeout", 1),
    ("kernel/src/task/scheduler.rs", "impl Scheduler::fn block_current_for_signal", 1),
    ("kernel/src/task/scheduler.rs", "impl Scheduler::fn block_current_for_signal_with_context", 1),
    ("kernel/src/task/scheduler.rs", "impl Scheduler::fn block_current_for_timer", 1),
    ("kernel/src/task/scheduler.rs", "impl Scheduler::fn block_ready_user_thread", 1),
    ("kernel/src/task/waitqueue.rs", "impl WaitQueue::fn begin_wait", 1),
    ("kernel/src/task/waitqueue.rs", "impl WaitQueue::fn begin_wait_if", 1),
    // #1649: x86_64 blocks the current thread under its own CPU's run-queue
    // lock. `rq::block_current` is the one body that publishes every blocked
    // kind there and departs the thread from the one queue a thread this CPU
    // owns can be on; `CurrentSched`'s members forward to it, or to the
    // `Scheduler` primitive of the same name under the whole scheduler.
    ("kernel/src/task/scheduler/rq.rs", "fn block_current", 1),
    // #1649: a job stop parks a Ready user thread under the lock of the CPU
    // that owns it (`scheduler::park_for_stop`), not the whole scheduler.
    ("kernel/src/task/scheduler/rq.rs", "#[cfg(target_arch=x86_64)] fn block_ready_user_thread", 1),
    ("kernel/src/task/scheduler.rs", "impl CurrentSched<'_>::fn block_current", 1),
    ("kernel/src/task/scheduler.rs", "impl CurrentSched<'_>::fn block_current_for_child_exit", 1),
    ("kernel/src/task/scheduler.rs", "impl CurrentSched<'_>::fn block_current_for_io", 1),
    ("kernel/src/task/scheduler.rs", "impl CurrentSched<'_>::fn block_current_for_io_with_timeout", 1),
    ("kernel/src/task/scheduler.rs", "impl CurrentSched<'_>::fn block_current_for_signal", 1),
    ("kernel/src/task/scheduler.rs", "impl CurrentSched<'_>::fn block_current_for_signal_with_context", 1),
    ("kernel/src/task/scheduler.rs", "impl CurrentSched<'_>::fn block_current_for_timer", 1),
    ("kernel/src/task/scheduler.rs", "impl CurrentSched<'_>::fn block_current_in_syscall", 1),
];
/// Census A: every right-hand-side publication of a `ThreadState::Blocked*`
/// value under `kernel/src`. The production rows are all blocking-family
/// primitives, which `validate_blocked_state_publication_family` asserts as a
/// derived rule; the `#[cfg(test)]` row is a fixture, exempt from that rule
/// but still pinned here so a new fixture is re-anchored deliberately.
#[rustfmt::skip]
const BLOCKED_STATE_PUBLICATIONS: &[(&str, &str, usize)] = &[
    ("kernel/src/task/scheduler.rs", "#[cfg(all(test,target_arch=x86_64))] mod tests::fn test_unblock_does_not_duplicate_ready_queue", 1),
    ("kernel/src/task/scheduler.rs", "impl Scheduler::fn block_current_for_child_exit", 1),
    ("kernel/src/task/scheduler.rs", "impl Scheduler::fn block_current_for_compositor", 1),
    ("kernel/src/task/scheduler.rs", "impl Scheduler::fn block_current_for_io_publish", 1),
    ("kernel/src/task/scheduler.rs", "impl Scheduler::fn block_current_for_signal_with_context", 1),
    ("kernel/src/task/scheduler.rs", "impl Scheduler::fn block_current_for_timer", 1),
    ("kernel/src/task/scheduler.rs", "impl Scheduler::fn block_current_inner", 1),
    ("kernel/src/task/scheduler.rs", "impl Scheduler::fn block_ready_user_thread", 1),
    // #1649: the x86_64 run-queue-lock block publishes each of its five kinds.
    ("kernel/src/task/scheduler/rq.rs", "fn block_current", 5),
    ("kernel/src/task/scheduler/rq.rs", "#[cfg(target_arch=x86_64)] fn block_ready_user_thread", 1),
];
/// Census B: stores into a field named `state` whose right-hand side is opaque
/// (not a path), the shape that would launder a blocked publication past census
/// A. The rows are fixtures, departure probes that restore a snapshot, a PRNG
/// counter and a socket state machine; a production opaque store on a thread
/// would arrive here as a new row.
#[rustfmt::skip]
const OPAQUE_THREAD_STATE_STORES: &[(&str, &str, usize)] = &[
    // GPU ABI Counters.state is the u64 LIVE/WARMING/QUARANTINED/RESET
    // context-state output, not thread state (#1909, S27).
    ("kernel/src/gpu/mod.rs", "fn op_counters", 1),
    // BreenFS allocator state (`SpaceState`: dead nodes, FREE index,
    // quarantine, data goal), not thread state. Recovery installs a prepared
    // candidate's state into its census (#3529), and a continuing transaction
    // takes over its predecessor's (#3498). Both receivers are a parameter or a
    // local, which the self-rooted field resolver cannot type.
    ("kernel/src/fs/breenfs/recovery_service.rs", "fn install", 1),
    ("kernel/src/fs/breenfs/txn.rs", "impl<'a, S: NodeStore> Transaction<'a, S>::fn continue_with", 1),
    // A TCP socket's own state machine (`TcpSockState`), whose every change is
    // this one store; no thread's state is involved. The value is a parameter.
    ("kernel/src/socket/tcp.rs", "impl Inner::fn enter", 1),
    // The #647 departure probe restores the state it snapshotted rather than
    // naming a variant, so its restore is an opaque store by construction. It is
    // the census's first non-fixture row: the probe is boot-test wiring, which
    // the polarity-aware cfg predicate correctly reads as production
    // configuration rather than a `test`-cfg fixture.
    ("kernel/src/task/scheduler.rs", "impl Scheduler::#[cfg(feature=boot_tests)] fn block_current_departure_gate", 1),
    // The core-proof departure probe restores the state it snapshotted, for the
    // same reason and in the same shape as the gate above.
    ("kernel/src/task/scheduler.rs", "#[cfg(feature=coreproof)] fn block_current_coreproof_probe", 1),
    ("kernel/src/task/scheduler.rs", "#[cfg(all(test,target_arch=x86_64))] mod tests::fn make_thread", 1),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn clone_admission_oracle_test::fn test_thread", 1),
];
/// Census C: struct-literal `state:` fields whose value is a `ThreadState`
/// path. Neither census A (which requires an `=` immediately before the path)
/// nor census B (which requires a `.state =` field store) can see a thread that
/// is *constructed* already blocked, so this is the third publication shape.
/// Two deliberate choices: the census is over every variant rather than
/// `Blocked*` alone, so it starts non-empty and the registration ratchet can
/// prove it is not vacuous; and the variant is carried in the row tag, so
/// flipping an anchored `Ready` construction to `Blocked` in place — which
/// leaves the row count untouched — is a divergence too.
///
/// The `sys_clone` row is the census's first finding and corrects the premise
/// it was built on: #650 recorded this shape as dormant, and it is not. A clone
/// child is *constructed* `Blocked` under the fully qualified spelling and made
/// ready at its admission point, so it is a live production blocked-state
/// publication that the DEBT-3 blocking inventory never saw. It is anchored
/// rather than ruled a defect because the publication is paired: the same
/// function readies the thread once its setup completes. It is deliberately not
/// subject to `validate_blocked_state_publication_family` — that rule reads a
/// blocked publication as a park and demands a blocking-family name, which an
/// admission-time initial state is not. Extending the rule to constructions is
/// the P9 admission-interlock question, not this census's.
#[rustfmt::skip]
const THREAD_STATE_CONSTRUCTIONS: &[(&str, &str, usize)] = &[
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=aarch64)] fn create_main_thread_with_sp => Ready", 1),
    // #713: x86 gained an SP-carrying thread creator (mirrors aarch64's sibling
    // row above), a distinct Ready construction.
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=x86_64)] fn create_main_thread_with_sp => Ready", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=x86_64)] fn fork_process_with_context => Ready", 1),
    ("kernel/src/syscall/clone.rs", "fn sys_clone_thread => Blocked", 1),
    // The core-proof driver's census scratch arrays, each initialised to the
    // same `Running` placeholder the strand oracle uses below. None of these
    // is a thread publication: all three are array fill values immediately
    // overwritten by `collect_strand_census` before anything reads them.
    // `driver_h.rs`'s row is Component H's own scratch buffer
    // (`corroborating_nonprogress_bit`, rung 3 section 1.4) -- the same
    // shape as `driver_a.rs`'s, just a distinct call site (#743: this row
    // was missing when Component H landed, which is what reddened the
    // ratchet).
    ("kernel/src/proof/driver_a.rs", "fn strand_census => Running", 1),
    ("kernel/src/proof/driver_h.rs", "fn corroborating_nonprogress_bit => Running", 1),
    ("kernel/src/task/strand_oracle.rs", "fn sample_once => Running", 1),
    ("kernel/src/task/thread.rs", "impl Thread::#[cfg(target_arch=aarch64)] fn new => Ready", 1),
    ("kernel/src/task/thread.rs", "impl Thread::#[cfg(target_arch=aarch64)] fn new_kernel => Ready", 1),
    ("kernel/src/task/thread.rs", "impl Thread::#[cfg(target_arch=aarch64)] fn new_userspace => Ready", 1),
    ("kernel/src/task/thread.rs", "impl Thread::#[cfg(target_arch=aarch64)] fn new_with_id => Ready", 1),
    ("kernel/src/task/thread.rs", "impl Thread::#[cfg(target_arch=x86_64)] fn new_prepared => Ready", 1),
    ("kernel/src/task/thread.rs", "impl Thread::#[cfg(target_arch=x86_64)] fn new_kernel => Ready", 1),
    ("kernel/src/task/thread.rs", "impl Thread::#[cfg(target_arch=x86_64)] fn new_userspace => Ready", 1),
    ("kernel/src/task/thread.rs", "impl Thread::#[cfg(target_arch=x86_64)] fn new_with_id => Ready", 1),
    ("kernel/src/test_framework/registry.rs", "fn run_census_widen_oracle => Running", 2),
    ("kernel/src/test_framework/registry.rs", "fn run_loopback_recv_wake_test_inner => Running", 1),
];
/// Census D: `use … ThreadState as ALIAS` renamings. Censuses A and C resolve
/// same-file aliases into their needle set, but a renaming that is re-exported
/// and read from another file leaves no `ThreadState` token in the reading file
/// at all, which same-file resolution structurally cannot see. So the renaming
/// itself is censused. The table is empty because the tree has no alias: an
/// alias arriving anywhere is a divergence that must be re-anchored
/// deliberately. Its emptiness is why the registration ratchet proves this
/// census non-vacuous with a positive control instead of a row count.
#[rustfmt::skip]
const THREAD_STATE_ALIASES: &[(&str, &str, usize)] = &[
];
#[rustfmt::skip]
const RAW_SCHEDULER_LOCK_SITES: &[(&str, &str, usize)] = &[
    ("kernel/src/task/scheduler.rs", "fn lock_scheduler", 1),
    ("kernel/src/task/scheduler.rs", "fn try_lock_scheduler", 1),
    // #1649: x86_64 reclamation takes the scheduler-wide lock without the
    // run-queue locks, through this instrumented wrapper.
    ("kernel/src/task/scheduler.rs", "#[cfg(target_arch=x86_64)] fn try_lock_scheduler_list", 1),
];
#[rustfmt::skip]
const PROCESS_MEMORY_FRAME_RETURNS: &[(&str, &str, usize)] = &[
    // #3652: F5 returns the sentinel frame its injected-failure fixture took
    // when mapping it fails.
    ("kernel/src/memory/process_memory.rs", "#[cfg(feature=boot_tests)] fn page_table_custody_disposition_gate_test", 3),
];
#[rustfmt::skip]
const RETURN_LEASE_DEFINITION: &[(&str, &str, usize)] = &[
    ("kernel/src/memory/frame_allocator.rs", "fn return_lease", 1),
];
#[rustfmt::skip]
const RETURN_LEASE_PRODUCTION_CALLS: &[(&str, &str, usize)] = &[
    ("kernel/src/memory/frame_allocator.rs", "fn deallocate_frame", 1),
    ("kernel/src/memory/frame_allocator.rs", "fn deallocate_leaf_frame", 1),
    // #583: a dropped GuardedStack gives back its user stack's external leaves.
    ("kernel/src/memory/frame_allocator.rs", "fn release_external_leaf_frame", 1),
    // E1-6: a slab page goes back with no logging, under its cache lock.
    ("kernel/src/memory/frame_allocator.rs", "fn deallocate_slab_frame", 1),
    // E1-8: a contiguous run whose claim is refused part way returns the
    // frames it had claimed by their leases.
    ("kernel/src/memory/frame_allocator.rs", "fn allocate_run", 1),
    ("kernel/src/memory/process_memory.rs", "impl ProcessPageTable::fn retire_bounded", 2),
    // G35: live unmap returns empty tables after unlink and invalidation.
    ("kernel/src/memory/process_memory.rs", "impl crate::memory::table_reclaim::TableOps for ReclaimTables<'_>::fn release", 1),
    // E1-12: frames not yet linked into a table, which no walker can reach, go
    // back on a refusal: the x86 root when its PDPT frame is refused, and
    // the table frames prepare_user_range took before a later refusal.
    ("kernel/src/memory/process_memory.rs", "impl ProcessPageTable::#[cfg(target_arch=x86_64)] fn new", 1),
    ("kernel/src/memory/process_memory.rs", "impl ProcessPageTable::fn prepare_user_range", 1),
    // #3445: a pathname-cache page is one directly mapped frame taken with
    // allocate_frame_leased and held only by its (non-Clone) Page. Its Drop
    // drops the value in place, then returns the frame by that lease, once,
    // through the choke point; no mapping or other owner outlives it.
    ("kernel/src/fs/vfs/path_cache_page.rs", "impl<T> Drop for Page<T>::fn drop", 1),
];
#[rustfmt::skip]
const RETURN_LEASE_BOOT_FIXTURE_CALLS: &[(&str, &str, usize)] = &[
    // E1-8: case E returns the frames of a split block one at a time.
    ("kernel/src/memory/frame_allocator_tests.rs", "fn frame_custody_refusal_gate_test", 9),
    ("kernel/src/memory/frame_allocator_tests.rs", "fn healthy_round_trip", 1),
    ("kernel/src/memory/frame_allocator_tests.rs", "fn stale_lease_fixture", 1),
];
#[rustfmt::skip]
const TABLE_RECORDER_SITES: &[(&str, &str, usize)] = &[
    ("kernel/src/memory/process_memory.rs", "impl ProcessPageTable::fn map_page_as", 1),
    ("kernel/src/memory/process_memory.rs", "impl ProcessPageTable::fn update_page_flags", 1),
];
#[rustfmt::skip]
const PROCESS_PAGE_TABLE_ABANDON_SITES: &[(&str, &str, usize)] = &[
    // An exit whose leaves are released (a non-live ARM64 root, or an earlier
    // terminate) retires its tables through a receipt, so production abandons a
    // table only when a receipt cannot be queued; the release helper that still
    // abandons is a boot-test fixture.
    ("kernel/src/task/process_task.rs", "fn abandon_unqueued_reclaim => AbandonReason::NoArchPipeline", 1),
    ("kernel/src/task/process_task.rs", "fn abandon_unqueued_reclaim => AbandonReason::NoProofPipeline", 1),
    ("kernel/src/task/process_task.rs", "#[cfg(feature=boot_tests)] fn release_process_resources => AbandonReason::NoProofPipeline", 1),
];
#[rustfmt::skip]
const PROCESS_PAGE_TABLE_RETIRE_SITES: &[(&str, &str, usize)] = &[
    ("kernel/src/memory/process_memory.rs", "#[cfg(feature=boot_tests)] fn page_table_custody_disposition_gate_test", 1),
    ("kernel/src/memory/process_memory.rs", "impl Drop for UnpublishedPageTable::fn drop", 1),
    // E1-12: a refused custody box retires the never-installed table it was
    // handed, as the Drop above does.
    ("kernel/src/memory/process_memory.rs", "impl UnpublishedPageTable::fn new", 1),
    // #3652: a table whose initial mappings (the clock page) fail inside
    // ProcessPageTable::new has not been returned to any caller, so it is
    // retired there rather than dropped Undecided.
    ("kernel/src/memory/process_memory.rs", "impl ProcessPageTable::fn map_initial", 1),
    ("kernel/src/memory/process_memory.rs", "impl ProcessPageTable::fn cleanup_for_exec", 1),
    ("kernel/src/task/process_task.rs", "#[cfg(feature=boot_tests)] fn reclaim_progress_gate_test", 4),
    ("kernel/src/task/process_task.rs", "impl PendingProcessReclaim::fn reclaim_bounded", 1),
];
#[rustfmt::skip]
const PENDING_RECLAIM_BOUNDED_SITES: &[(&str, &str, usize)] = &[
    ("kernel/src/task/process_task.rs", "fn reclaim_deferred_process_resources_for_pass", 1),
    // DEV-320: retirement at exit, only after `exit_root_proof` shows the
    // roots bound on no other CPU and named by no shadow, cached root or live
    // row, and after their ASIDs are invalidated in the inner-shareable domain.
    ("kernel/src/task/process_task.rs", "fn retire_now_or_queue", 1),
    ("kernel/src/task/process_task.rs", "#[cfg(feature=boot_tests)] fn reclaim_progress_gate_test", 1),
];
#[rustfmt::skip]
/// E1-3: the frame metadata is carved from the boot range set, once per
/// architecture, before the set is published.
const FRAME_METADATA_BUILD_CALLS: &[(&str, &str, usize)] = &[
    ("kernel/src/memory/frame_allocator.rs", "#[cfg(target_arch=x86_64)] fn init", 1),
    ("kernel/src/platform_config.rs", "#[cfg(target_arch=aarch64)] fn frame_pool_over", 1),
];
#[rustfmt::skip]
const PROCESS_PAGE_TABLE_CONSTRUCTORS: &[(&str, &str, usize)] = &[
    ("kernel/src/arch_impl/aarch64/syscall_entry.rs", "fn sys_fork_aarch64", 1),
    // E25 ruling 101: a filesystem image (exec, spawn, init) is read straight
    // into the frames of the table it is mapped into, so the shared loader
    // builds that table while the file lease is held; constructors take it over.
    ("kernel/src/exec_elf.rs", "#[cfg(not(test))] impl MappedElf::fn load", 1),
    // E1-3 removes the root built for the free-list contention oracle.
    // #3652 adds F5's table, whose initial mapping is made to fail.
    ("kernel/src/memory/process_memory.rs", "#[cfg(feature=boot_tests)] fn page_table_custody_disposition_gate_test", 6),
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=aarch64)] fn create_process", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=aarch64)] fn build_process_with_argv_at", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=aarch64)] fn exec_process", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=aarch64)] fn prepare_exec_image", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=x86_64)] fn build_process_at", 1),
    // #713: x86 spawn()'s own construction path, a distinct page-table constructor.
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=x86_64)] fn build_process_with_argv_at", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=x86_64)] fn exec_process", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=x86_64)] fn prepare_exec_image", 1),
    ("kernel/src/process/manager.rs", "impl ProcessManager::#[cfg(target_arch=x86_64)] fn fork_process_with_context", 1),
    // The unpublished-construction guard's own gate leg builds one table, commits it through the guard, then releases it (issue 588).
    ("kernel/src/process/unpublished.rs", "#[cfg(feature=boot_tests)] fn commit_preserves_live_table_for_gate", 1),
    ("kernel/src/syscall/handlers.rs", "#[cfg(target_arch=x86_64)] fn sys_fork_with_parent_context", 1),
    ("kernel/src/task/process_task.rs", "#[cfg(all(feature=boot_tests,target_arch=x86_64))] fn boot_page_table_reclaim", 1),
    ("kernel/src/task/process_task.rs", "#[cfg(feature=boot_tests)] fn boot_oversized_page_table", 1),
    // E1-3 removes the root built for the x86 free-list contention oracle.
    ("kernel/src/task/process_task.rs", "#[cfg(feature=boot_tests)] fn reclaim_progress_gate_test", 2),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn fork_exit_defer_reclaim_pairing_test", 4),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(all(feature=boot_tests,target_arch=x86_64))] fn exec_supersede_cohort_test", 3),
    // The ownership oracle constructs the fork arm's parent page table plus one page table for each of its two fork children.
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn kernel_stack_ownership_oracle_test", 3),
];
#[rustfmt::skip]
const DEFERRED_RECLAIM_DRAIN_SITES: &[(&str, &str, usize)] = &[
    ("kernel/src/arch_impl/aarch64/context_switch.rs", "fn run_deferred_reclamation", 1),
    ("kernel/src/arch_impl/aarch64/syscall_entry.rs", "fn sys_fork_aarch64", 1),
    // DEV-359(3)(b): x86's idle loop drains through `reclaim_while_idle`, one
    // bounded pass after another until a pass makes no progress or work waits.
    ("kernel/src/task/reclaim_drain.rs", "#[cfg(target_arch=x86_64)] fn reclaim_while_idle", 1),
    ("kernel/src/process/mod.rs", "fn exit_process_and_retire", 1),
    // #713: sys_spawn drains before consuming another finite kernel-stack pool
    // slot, mirroring sys_fork_with_parent_context's own ordering.
    ("kernel/src/syscall/handlers.rs", "#[cfg(target_arch=x86_64)] fn sys_spawn", 1),
    // #745: sys_fork_with_parent_context itself gained the drain call it was
    // missing (the comment above already assumed it did) -- narrow-window
    // reclaim call, no PM guard live.
    ("kernel/src/syscall/handlers.rs", "#[cfg(target_arch=x86_64)] fn sys_fork_with_parent_context", 1),
    // #721 K12: sys_execv_with_frame's production arm drains before exec consumes
    // another finite kernel-stack-pool slot (the GuardedStack allocation
    // exec_process_with_argv makes for its manually-mapped user stack), mirroring
    // sys_spawn's identical ordering above.
    ("kernel/src/syscall/handlers.rs", "#[cfg(target_arch=x86_64)] fn sys_execv_with_frame", 1),
    // Ruling S2: an exec waiting for the other threads of its process drives
    // the drain each interval, so the dead leader's row retires and the exec
    // can take it over.
    ("kernel/src/syscall/exec.rs", "fn wait_for_other_threads", 1),
    // #653 delta (3): the boot-test arm that drives the nested-refusal residual
    // through the real production entry point. It is a test caller, not a
    // production one, and it is cfg'd to the boot-test profile.
    ("kernel/src/task/process_task.rs", "#[cfg(feature=boot_tests)] fn boot_prove_nested_drain_refusal", 1),
    // Ruling S26: the reclaim daemon drains on a timer, so a machine whose CPUs
    // stay busy still retires dead processes' page tables and address spaces.
    ("kernel/src/task/process_task.rs", "fn reclaim_daemon", 1),
];
/// Whole-tree writes include the boot-test alias arm. The separate production
/// subset check in the page-table validator remains fixed to clone.rs +
/// manager.rs + process.rs and exactly one non-`None` write.
#[rustfmt::skip]
const THREAD_GROUP_WRITES: &[(&str, &str, usize)] = &[
    ("kernel/src/syscall/clone.rs", "fn sys_clone_thread", 1),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn init_group_refusal_oracle_test", 1),
];
/// `call_offsets` excludes the `refuses_init_group_clone` definition itself, so
/// this census contains consultations only.
#[rustfmt::skip]
const INIT_GROUP_REFUSAL_CONSULTATIONS: &[(&str, &str, usize)] = &[
    ("kernel/src/syscall/clone.rs", "fn sys_clone_thread", 1),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn init_group_refusal_oracle_test", 5),
];
/// `call_offsets` excludes the `designated_init` definition itself. Production
/// readers and `boot_tests`-only oracle readers remain separate shape anchors.
#[rustfmt::skip]
const DESIGNATED_INIT_READS: &[(&str, &str, usize)] = &[
    ("kernel/src/main_aarch64.rs", "#[cfg(target_arch=aarch64)] fn start_init_from_elf", 1),
    ("kernel/src/syscall/clone.rs", "fn refuses_init_group_clone", 1),
    // #2629 repairs a395d3ec's literal-PID shutdown authority. Pin the one
    // designation read used for both caller authorization and survivor checks.
    ("kernel/src/syscall/reboot.rs", "fn sys_reboot", 1),
    // K61: with Ctrl-Alt-Del restart off, reboot(2) has the keystroke send
    // SIGINT to init; this reads the designation to find it.
    ("kernel/src/syscall/reboot.rs", "fn take_ctrl_alt_del", 1),
    ("kernel/src/syscall/signal.rs", "fn send_signal_to_all_processes", 1),
    ("kernel/src/task/process_task.rs", "impl ProcessScheduler::fn thread_exit", 1),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn init_designation_oracle_test", 10),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn init_group_refusal_oracle_test", 2),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn init_group_walk_census", 1),
    ("kernel/src/main.rs", "#[cfg(all(target_arch=x86_64,not(any(feature=testing,feature=interactive,feature=disable_x86_prod_init))))] fn launch_x86_production_init", 1),
];
#[rustfmt::skip]
const CLEAR_CHILD_TID_EXIT_SITES: &[(&str, &str, usize)] = &[
    ("kernel/src/arch_impl/aarch64/syscall_entry.rs", "fn sys_exit_aarch64", 1),
    ("kernel/src/syscall/handlers.rs", "fn end_thread", 1),
];
#[rustfmt::skip]
const BTRT_PROCESS_EXIT_REPORTS: &[(&str, &str, usize)] = &[
    // Both exit paths redeem a claimed report through this one helper.
    ("kernel/src/task/process_task.rs", "fn redeem_exit_report", 1),
];
#[rustfmt::skip]
// P6a PR-2 re-derivation, per delta: the bump moved with the raw removal into
// `take_row_unconditionally`. Both entry points — the unconditional destructor
// and the join's `remove_row_joined` — reach it, so P1's parked-reclaimer `{row}`
// unpark trigger keeps being driven by every removal, joined or not.
const ROW_REMOVAL_EPOCH_BUMPS: &[(&str, &str, usize)] = &[
    ("kernel/src/process/manager.rs", "impl ProcessManager::fn take_row_unconditionally", 1),
];

/// The blocking-primitive families, pinned by name *prefix* so that a tenth
/// primitive is caught however it is named: an exact-name list only ever sees
/// the nine that already exist, so `block_current_probe` would be invisible.
/// The nine current definitions are still pinned individually by
/// `BLOCKING_PRIMITIVES`. `block_ready` is the job-control member: it blocks a
/// stopped process's ready, off-CPU thread rather than the current one, and
/// owns that thread's ready-queue departure as the others own theirs.
const BLOCKING_NAME_PREFIXES: &[&str] = &["block_current", "block_ready", "begin_wait"];

/// #663 M2: every call site of `remove_from_ready_queue` under `kernel/src`,
/// by enclosing item, whatever the receiver — `Scheduler`'s tid-keyed queue
/// departure and `ProcessManager`'s pid-keyed one share the method name, and
/// this census does not need to tell them apart to do its job. It exists
/// alongside `validate_block_family_callers_own_no_departure` rather than
/// instead of it: that rule is item-scoped and reads a departure written
/// directly in a blocking-family caller's own body, but a departure moved one
/// call deeper — a caller invokes a helper, and the helper's body holds the
/// dequeue — escapes it, because neither the caller (no departure shape in its
/// own body) nor the helper (not a blocking-family caller) trips the rule. A
/// new helper anywhere is still a new call site, so it is still a new row
/// here, and `validate_census`'s exact match forces it to be re-anchored
/// deliberately rather than pass silently. This is a backstop, not a
/// classifier: it does not decide whether a new site is correct, only that
/// someone must look at it.
#[rustfmt::skip]
const REMOVE_FROM_READY_QUEUE_CALL_SITES: &[(&str, &str, usize)] = &[
    // #1958 / S24: remove only the unscheduled PTY fixture creation returned.
    ("kernel/src/test_framework/registry.rs", "fn test_arm64_pty_ioctl_path", 1),
    ("kernel/src/arch_impl/aarch64/context_switch.rs", "fn drain_asm_resume_pc_refusals", 2),
    ("kernel/src/arch_impl/aarch64/context_switch.rs", "fn exit_schedule_trampoline", 1),
    ("kernel/src/arch_impl/aarch64/exception.rs", "fn terminate_current_scheduler_thread", 1),
    // E1-13 removed the x86 sys_spawn and sys_fork_with_parent_context
    // teardown arms: the scheduler's copy of the child's main thread is made
    // before the row is inserted, so no published row lacks one.
    ("kernel/src/task/scheduler.rs", "#[cfg(all(test,target_arch=x86_64))] mod tests::fn test_unblock_does_not_duplicate_ready_queue", 1),
    ("kernel/src/task/scheduler.rs", "#[cfg(target_arch=aarch64)] fn terminate_thread_best_effort", 1),
    // Slice 3e (#562 lane): the pin-guard oracle drives 3 of the 11 migration
    // sites in turn and clears the probe thread off 8 of 8 per-CPU queues
    // between the legs, so each leg reads the destination of its own site
    // rather than the one before it. Boot-tests only, and the probe is
    // published and withdrawn inside 1 scheduler-lock acquisition.
    ("kernel/src/task/scheduler.rs", "impl Scheduler::#[cfg(all(target_arch=aarch64,feature=boot_tests))] fn run_pin_guard_oracle", 3),
    // #1649: the x86_64 run-queue-lock block departs its thread from this
    // CPU's queue (`rq::Held::remove_from_ready_queue`).
    ("kernel/src/task/scheduler/rq.rs", "fn block_current", 1),
    // #1649: under the run-queue lock of the CPU that owns the thread, a job
    // stop parks a Ready user thread off its queue, reclamation drops a freed
    // thread from it, and a new pin moves a thread queued on a CPU it no
    // longer allows to its home.
    ("kernel/src/task/scheduler/rq.rs", "#[cfg(target_arch=x86_64)] fn block_ready_user_thread", 1),
    ("kernel/src/task/scheduler/rq.rs", "#[cfg(target_arch=x86_64)] fn reclaim", 1),
    ("kernel/src/task/scheduler/rq.rs", "#[cfg(target_arch=x86_64)] fn repin", 1),
    ("kernel/src/task/scheduler/rq/arm64.rs", "impl Dispatch::fn fix_stale_idle_cpu_state", 1),
    ("kernel/src/task/scheduler/rq/arm64.rs", "impl Dispatch::fn remove_from_ready_queue", 1),
    // Ruling S26: the busy-CPU reclaim oracle (boot_tests; module gated in
    // kernel/src/task/mod.rs).
    ("kernel/src/task/reclaim_busy_oracle.rs", "fn retire_through_exit_path", 1),
    ("kernel/src/test_exec.rs", "fn test_exec_real_userspace", 1),
    ("kernel/src/test_exec.rs", "fn test_exec_without_scheduling", 1),
    ("kernel/src/test_exec.rs", "fn test_shell_fork_exec", 1),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(all(feature=boot_tests,target_arch=aarch64))] fn creating_dispatch_refusal_test::fn retire_and_remove_owned_row", 1),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn clone_admission_oracle_test::fn exit_and_remove_row", 1),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn exec_detach_oracle_test::fn retire_and_remove_owned_row", 1),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn init_designation_oracle_test", 4),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn init_group_refusal_oracle_test", 3),
    ("kernel/src/tracing/providers/teardown.rs", "#[cfg(feature=boot_tests)] fn kernel_stack_ownership_oracle_test::fn retire_and_remove_owned_row", 1),
];

fn validate_remove_from_ready_queue_call_sites(
    sources: &[(String, String)],
) -> Result<(), Vec<String>> {
    validate_census(
        &census(sources, |source, mask| {
            method_call_offsets(source, mask, "remove_from_ready_queue")
        }),
        REMOVE_FROM_READY_QUEUE_CALL_SITES,
    )
}

fn validate_reclaim_enqueue_callers(
    sources: &[(String, String)],
) -> Result<(), Vec<String>> {
    // Both entry points queue a receipt: the reserved form queues into room
    // held before a commit with no error return (exec, E1-13).
    validate_census(
        &census(sources, |source, mask| {
            let mut calls = call_offsets(source, mask, "enqueue_process_reclaim");
            calls.extend(call_offsets(source, mask, "enqueue_reserved_process_reclaim"));
            calls.sort_unstable();
            calls
        }),
        RECLAIM_ENQUEUE_CALLS,
    )
}

fn validate_exit_process_entry_points(
    sources: &[(String, String)],
) -> Result<(), Vec<String>> {
    let mut failures = Vec::new();
    record(
        &mut failures,
        "exit_process_and_retire callers",
        validate_census(
            &census(sources, |source, mask| {
                call_offsets(source, mask, "exit_process_and_retire")
            }),
            EXIT_PROCESS_AND_RETIRE_CALLS,
        ),
    );
    record(
        &mut failures,
        "exit_process_locked callers",
        validate_census(
            &census(sources, |source, mask| {
                method_call_offsets(source, mask, "exit_process_locked")
            }),
            EXIT_PROCESS_LOCKED_CALLS,
        ),
    );
    if !census(sources, |source, mask| {
        method_call_offsets(source, mask, "exit_process")
    })
    .is_empty()
    {
        failures.push("unexpected exit_process method caller".to_owned());
    }
    record(
        &mut failures,
        "exit_process_by_pid callers",
        validate_census(
            &census(sources, |source, mask| {
                call_offsets(source, mask, "exit_process_by_pid")
            }),
            EXIT_PROCESS_BY_PID_CALLS,
        ),
    );
    record(
        &mut failures,
        "exit_process_for_teardown_test callers",
        validate_census(
            &census(sources, |source, mask| {
                call_offsets(source, mask, "exit_process_for_teardown_test")
            }),
            EXIT_PROCESS_FOR_TEARDOWN_TEST_CALLS,
        ),
    );
    failures.is_empty().then_some(()).ok_or(failures)
}

/// Every definition whose name begins with a blocking-family prefix, at any
/// visibility. Visibility is not what makes something a blocking primitive:
/// filtering on a literal `pub` token hid `pub(crate)` members from the census
/// entirely, because the code byte before `fn` there is `)`.
fn blocking_primitive_offsets(source: &str, mask: &[bool]) -> Vec<usize> {
    BLOCKING_NAME_PREFIXES
        .iter()
        .flat_map(|prefix| {
            definition_prefix_offsets(source, mask, prefix)
                .into_iter()
                .map(|(_, brace)| brace)
        })
        .collect()
}

fn validate_blocking_primitives(sources: &[(String, String)]) -> Result<(), Vec<String>> {
    validate_census(
        &census(sources, blocking_primitive_offsets),
        BLOCKING_PRIMITIVES,
    )
}

/// The start of the whole path expression whose tail begins at `offset`: walk
/// back over every `SEGMENT::` qualifier. Without this, the fully qualified
/// `crate::task::thread::ThreadState::Blocked` spelling escapes the assignment
/// test entirely — the code byte before the needle there is `:`, not `=` — and
/// a direct write can hide behind an import-free path. A mutation reverting
/// `kthread_park` to its inline write proved exactly that hole.
fn path_expression_start(source: &str, mask: &[bool], offset: usize) -> usize {
    let bytes = source.as_bytes();
    let mut start = offset;
    loop {
        let Some(colon) = previous_code(source, mask, start) else {
            return start;
        };
        if bytes[colon] != b':' {
            return start;
        }
        let Some(separator) = previous_code(source, mask, colon) else {
            return start;
        };
        if bytes[separator] != b':' {
            return start;
        }
        let Some(segment_end) = previous_code(source, mask, separator) else {
            return start;
        };
        if !identifier_byte(bytes[segment_end]) {
            return start;
        }
        let mut segment_start = segment_end;
        while segment_start > 0
            && mask[segment_start - 1]
            && identifier_byte(bytes[segment_start - 1])
        {
            segment_start -= 1;
        }
        start = segment_start;
    }
}

/// The identifier beginning at `start`, or the empty string when the byte there
/// is not part of one.
fn identifier_beginning_at<'a>(source: &'a str, mask: &[bool], start: usize) -> &'a str {
    let bytes = source.as_bytes();
    if start >= bytes.len() || !mask[start] || !identifier_byte(bytes[start]) {
        return "";
    }
    let mut end = start;
    while end < bytes.len() && mask[end] && identifier_byte(bytes[end]) {
        end += 1;
    }
    &source[start..end]
}

/// Offsets of the alias identifier in every `use … ThreadState as ALIAS`
/// renaming. An alias renames the type out of every needle in this family, so
/// the renaming is both resolved (below) and censused (census D).
fn thread_state_alias_offsets(source: &str, mask: &[bool]) -> Vec<usize> {
    identifier_offsets(source, mask, "ThreadState")
        .into_iter()
        .filter_map(|offset| {
            let keyword = next_code(source, mask, offset + "ThreadState".len())?;
            if identifier_beginning_at(source, mask, keyword) != "as" {
                return None;
            }
            let alias = next_code(source, mask, keyword + "as".len())?;
            (!identifier_beginning_at(source, mask, alias).is_empty()).then_some(alias)
        })
        .collect()
}

/// Every spelling the `ThreadState` type answers to in this file: its own name
/// plus each same-file `use … as` renaming of it. Without this an alias hides a
/// publication from census A and a construction from census C, because the
/// needle those censuses match is the type's name.
fn thread_state_spellings(source: &str, mask: &[bool]) -> Vec<String> {
    let mut spellings = vec!["ThreadState".to_owned()];
    spellings.extend(
        thread_state_alias_offsets(source, mask)
            .into_iter()
            .map(|offset| identifier_beginning_at(source, mask, offset).to_owned()),
    );
    spellings.sort();
    spellings.dedup();
    spellings
}

/// Offsets of `<spelling>::Blocked*` paths. The tail is matched as a prefix, so
/// `Blocked`, `BlockedOnIO`, `BlockedOnSignal`, `BlockedOnChildExit` and
/// `BlockedOnTimer` are all covered by one needle, and the head is matched on
/// identifier boundaries, so a type whose name merely ends in `ThreadState` is
/// not read as this one.
fn blocked_variant_path_offsets(source: &str, mask: &[bool], spelling: &str) -> Vec<usize> {
    identifier_offsets(source, mask, spelling)
        .into_iter()
        .filter(|offset| code_follows(source, mask, offset + spelling.len(), "::Blocked"))
        .collect()
}

/// Offsets of `ThreadState::Blocked*` paths — under any same-file spelling of
/// the type — that sit on the right-hand side of an assignment.
/// `path_expression_start` covers the fully qualified spelling. Comparisons
/// (`==`, `!=`, `<=`, `>=`), `matches!` arms and call arguments are excluded by
/// construction — the census is the class of *publications*, not of mentions.
fn blocked_state_publication_offsets(source: &str, mask: &[bool]) -> Vec<usize> {
    let bytes = source.as_bytes();
    let mut offsets: Vec<usize> = thread_state_spellings(source, mask)
        .iter()
        .flat_map(|spelling| blocked_variant_path_offsets(source, mask, spelling))
        .filter(|offset| {
            let start = path_expression_start(source, mask, *offset);
            let Some(equals) = previous_code(source, mask, start) else {
                return false;
            };
            if bytes[equals] != b'=' {
                return false;
            }
            previous_code(source, mask, equals)
                .is_none_or(|before| !matches!(bytes[before], b'=' | b'!' | b'<' | b'>'))
        })
        .collect();
    offsets.sort_unstable();
    offsets.dedup();
    offsets
}

fn validate_blocked_state_publications(sources: &[(String, String)]) -> Result<(), Vec<String>> {
    validate_census(
        &census(sources, blocked_state_publication_offsets),
        BLOCKED_STATE_PUBLICATIONS,
    )
}

/// The offset just past the `(` opened at `open`, i.e. the matching `)`.
fn balanced_paren_close(text: &str, after_open: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    for index in after_open..bytes.len() {
        match bytes[index] {
            b'(' => depth += 1,
            b')' => {
                if depth == 0 {
                    return Some(index);
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    None
}

/// Top-level comma-separated arguments of a rendered cfg predicate list.
fn cfg_predicate_arguments(list: &str) -> Vec<&str> {
    let bytes = list.as_bytes();
    let mut arguments = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for index in 0..bytes.len() {
        match bytes[index] {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                arguments.push(list[start..index].trim());
                start = index + 1;
            }
            _ => {}
        }
    }
    let last = list[start..].trim();
    if !last.is_empty() {
        arguments.push(last);
    }
    arguments
}

/// Whether a rendered `#[cfg(...)]` predicate can hold ONLY when the `test`
/// configuration is enabled. Positive-shaped and polarity-aware, which the
/// old substring test was not: it read `test` anywhere inside the predicate as
/// a fixture marker, so `#[cfg(not(test))]` — production code, compiled in
/// exactly when `test` is OFF — was exempted from the family rule (PR #648
/// review, F2). `all(..)` inherits the requirement from any arm, `any(..)`
/// only from every arm, and `not(..)` never satisfies it. Every other atom
/// (`feature = "…"`, `target_arch = "…"`) is production configuration, so it
/// fails closed rather than exempting.
fn cfg_predicate_requires_test(predicate: &str) -> bool {
    let predicate = predicate.trim();
    for connective in ["all", "any"] {
        let Some(rest) = predicate.strip_prefix(connective) else {
            continue;
        };
        let Some(rest) = rest.strip_prefix('(').and_then(|rest| rest.strip_suffix(')')) else {
            continue;
        };
        let arguments = cfg_predicate_arguments(rest);
        if arguments.is_empty() {
            return false;
        }
        return match connective {
            "all" => arguments.iter().any(|argument| cfg_predicate_requires_test(argument)),
            _ => arguments.iter().all(|argument| cfg_predicate_requires_test(argument)),
        };
    }
    predicate == "test"
}

/// Whether a rendered item path names a test fixture, judged by shape: one of
/// the `#[cfg(...)]` attributes carried in the path holds only with the `test`
/// configuration enabled (`test`, `all(test,…)`, `any(test,test)`). Never a
/// list of fixture names, and never a bare mention of the word.
fn item_path_is_test_fixture(item: &str) -> bool {
    let mut cursor = 0usize;
    while let Some(relative) = item[cursor..].find("#[cfg(") {
        let start = cursor + relative + "#[cfg(".len();
        let Some(close) = balanced_paren_close(item, start) else {
            return false;
        };
        if cfg_predicate_requires_test(&item[start..close]) {
            return true;
        }
        cursor = close + 1;
    }
    false
}

/// The innermost function name in a rendered item path, or `None` when the path
/// names no function at all (in which case the family predicate fails closed).
fn item_path_function_name(item: &str) -> Option<&str> {
    let start = item.rfind("fn ")? + "fn ".len();
    let end = item[start..]
        .find(|character: char| !(character == '_' || character.is_ascii_alphanumeric()))
        .map_or(item.len(), |offset| start + offset);
    (end > start).then(|| &item[start..end])
}

/// The derived rule over census A's own rows: every production publication of a
/// blocked state must live inside a blocking-family primitive. This sees the
/// *class* — a new direct write anywhere under `kernel/src`, under any name and
/// in any file, fires it — which `BLOCKING_NAME_PREFIXES` alone cannot do,
/// because that census only sees definitions that already carry a family name.
/// Test fixtures are exempt from the naming rule but stay pinned by census A, so
/// a new fixture is still re-anchored deliberately.
fn validate_blocked_state_publication_family(
    sources: &[(String, String)],
) -> Result<(), Vec<String>> {
    let mut failures = Vec::new();
    for ((path, item), count) in census(sources, blocked_state_publication_offsets) {
        if item_path_is_test_fixture(&item) {
            continue;
        }
        let in_family = item_path_function_name(&item).is_some_and(|name| {
            BLOCKING_NAME_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix))
        });
        if !in_family {
            failures.push(format!(
                "{path} :: {item}  ({count} blocked-state publication(s) outside the blocking-primitive family)"
            ));
        }
    }
    failures.is_empty().then_some(()).ok_or(failures)
}

/// Stores into a `state` *field* whose right-hand side does not begin with a
/// path. That is the laundering shape `thread.state = state;`, which census A
/// cannot see because no `ThreadState::` token appears at the store itself.
/// Path-valued stores (`conn.state = TcpState::Established`,
/// `self.state = ProcessState::Running`) are excluded by construction rather
/// than by naming the modules they live in.
/// Resolve `self.state` through its enclosing impl and the struct's written
/// field type. Unknown receivers remain in the census (fail closed); a known
/// type counts as ThreadState only when that field's written type is
/// `ThreadState`, not because the field is named `state`.
fn known_non_thread_state_field(source: &str, mask: &[bool], offset: usize) -> bool {
    // 916dee1a added self.report.identity.state, a u32 GPU register snapshot.
    // Resolve a field chain from self through written local struct types.
    // Unknown receivers, fields and types remain in the opaque-store census.
    let mut fields = vec!["state".to_owned()];
    let mut cursor = offset;
    loop {
        let Some(dot) = previous_code(source, mask, cursor) else { return false; };
        if source.as_bytes()[dot] != b'.' { return false; }
        let Some(receiver) = preceding_identifier(source, mask, dot) else { return false; };
        if receiver == "self" { break; }
        cursor = match previous_code(source, mask, dot) {
            Some(end) => end + 1 - receiver.len(),
            None => return false,
        };
        fields.push(receiver);
    }
    let spans = item_spans(source, mask);
    let Some((_, _, implementation)) = spans.iter()
        .filter(|(open, close, name)| *open < offset && offset < *close && name.starts_with("impl "))
        .min_by_key(|(open, close, _)| close - open) else { return false; };
    let Some(name) = implementation.strip_prefix("impl ") else { return false; };
    let mut ty = name.to_owned();
    for field_name in fields.iter().rev() {
        let Some((_, body)) = struct_item_header_and_body(source, &ty) else { return false; };
        let body_mask = code_mask(body);
        let mut field_type = None;
        for field in identifier_offsets(body, &body_mask, field_name) {
            let Some(colon) = next_code(body, &body_mask, field + field_name.len()) else { continue; };
            if body.as_bytes()[colon] != b':' { continue; }
            let Some(start) = next_code(body, &body_mask, colon + 1) else { continue; };
            let end = body[start..].find([',', '}']).map_or(body.len(), |n| start + n);
            field_type = Some(normalized_code(&body[start..end]));
            break;
        }
        let Some(field_type) = field_type else { return false; };
        ty = field_type;
    }
    if thread_state_spellings(source, mask).iter().any(|spelling|
        ty == *spelling || ty.ends_with(&format!("::{spelling}"))) {
        return false;
    }
    // Option<ThreadState> is a sampled value, as in ThreadSample::state.
    // Assigning it cannot publish a scheduler Thread's state.
    matches!(ty.as_str(), "bool" | "u8" | "u16" | "u32" | "u64" | "usize" |
        "i8" | "i16" | "i32" | "i64" | "isize" | "Option<ThreadState>")
        || struct_item_header_and_body(source, &ty).is_some()
}

fn opaque_thread_state_store_offsets(source: &str, mask: &[bool]) -> Vec<usize> {
    let bytes = source.as_bytes();
    assignment_offsets(source, mask, "state")
        .into_iter()
        .filter(|offset| !known_non_thread_state_field(source, mask, *offset))
        .filter(|offset| {
            // A field store, not a local binding: `receiver.state = …`. The
            // receiver spelling is free, and a range expression (`..state`) is
            // excluded by the second byte test.
            let Some(dot) = previous_code(source, mask, *offset) else {
                return false;
            };
            bytes[dot] == b'.'
                && previous_code(source, mask, dot).is_some_and(|before| bytes[before] != b'.')
        })
        .filter(|offset| {
            let Some(operator) = next_code(source, mask, offset + "state".len()) else {
                return false;
            };
            let equals = if bytes[operator] == b'=' {
                operator
            } else {
                match next_code(source, mask, operator + 1) {
                    Some(equals) => equals,
                    None => return false,
                }
            };
            let Some(start) = next_code(source, mask, equals + 1) else {
                return false;
            };
            let mut cursor = start;
            while cursor < bytes.len()
                && mask[cursor]
                && (identifier_byte(bytes[cursor]) || bytes[cursor] == b':')
            {
                cursor += 1;
            }
            !source[start..cursor].contains("::")
        })
        .collect()
}

/// Method calls `.NAME(` where NAME begins with `prefix`. The family is named
/// by prefix everywhere else in this file for the same reason: an exact-name
/// list only ever sees the members that already exist.
fn method_call_prefix_offsets(source: &str, mask: &[bool], prefix: &str) -> Vec<usize> {
    let bytes = source.as_bytes();
    code_offsets(source, mask, prefix)
        .into_iter()
        .filter(|offset| {
            offset
                .checked_sub(1)
                .and_then(|before| bytes.get(before))
                .is_some_and(|byte| *byte == b'.')
        })
        .filter(|offset| {
            let mut end = offset + prefix.len();
            while bytes.get(end).is_some_and(|byte| identifier_byte(*byte)) {
                end += 1;
            }
            next_code(source, mask, end).is_some_and(|open| bytes[open] == b'(')
        })
        .collect()
}

/// A per-CPU ready-queue departure inside `body`: the family's inline scrub over
/// `per_cpu_queues`, or a call to the general-purpose dequeue. The departure is
/// recognised by shape, so a primitive satisfies the rule below by actually
/// departing the thread rather than by being added to a list of names.
fn contains_ready_queue_departure(body: &str) -> bool {
    let mask = code_mask(body);
    !method_call_offsets(body, &mask, "remove_from_ready_queue").is_empty()
        || (!identifier_offsets(body, &mask, "per_cpu_queues").is_empty()
            && !method_call_offsets(body, &mask, "retain").is_empty())
}

/// A `blocked_in_syscall = true` publication inside `body`. Clearing the flag is
/// deliberately not this shape: only code running on the thread itself may clear
/// it, which stays a caller's business, while setting it belongs to the blocking
/// primitive that publishes the state it describes.
fn publishes_blocked_in_syscall(body: &str) -> bool {
    let mask = code_mask(body);
    let bytes = body.as_bytes();
    assignment_offsets(body, &mask, "blocked_in_syscall")
        .into_iter()
        .any(|offset| {
            let Some(equals) = next_code(body, &mask, offset + "blocked_in_syscall".len()) else {
                return false;
            };
            next_code(body, &mask, equals + 1)
                .is_some_and(|value| identifier_beginning_at(body, &mask, value) == "true")
                && bytes[equals] == b'='
        })
}

/// The body of the item `path` names, or `None` when the file holds no such item.
fn item_body_in<'a>(sources: &'a [(String, String)], path: &str, item: &str) -> Option<&'a str> {
    let source = sources
        .iter()
        .find(|(candidate, _)| candidate == path)
        .map(|(_, contents)| contents)?;
    item_body_for_path(source, item)
}

/// #647's primitive-side rule, derived over census A's own rows: a production
/// publication of a blocked state must depart the thread from the per-CPU ready
/// queues in the same function that publishes it — i.e. under the one scheduler
/// lock acquisition the caller already holds. Publishing without departing
/// leaves a window in which a `Blocked` thread still names a ready queue, and
/// the dispatch loop refuses only `Terminated` candidates: it would dispatch
/// that thread exactly like a `Ready` one. Test fixtures manufacture a foreign
/// thread's state rather than parking themselves and are exempt, as they are
/// from the naming rule, while staying pinned by census A.
fn validate_blocked_publication_departs_ready_queue(
    sources: &[(String, String)],
) -> Result<(), Vec<String>> {
    let mut failures = Vec::new();
    let mut inspected = 0usize;
    for ((path, item), _) in census(sources, blocked_state_publication_offsets) {
        if item_path_is_test_fixture(&item) {
            continue;
        }
        inspected += 1;
        match item_body_in(sources, &path, &item) {
            Some(body) if contains_ready_queue_departure(body) => {}
            Some(_) => failures.push(format!(
                "{path} :: {item}  (publishes a blocked state without departing the ready queue)"
            )),
            None => failures.push(format!("{path} :: {item}  (publication body not found)")),
        }
    }
    if inspected == 0 {
        failures.push("no production blocked-state publication was inspected".to_owned());
    }
    failures.is_empty().then_some(()).ok_or(failures)
}

/// #647's caller-side rule: the blocking primitive owns the departure, so no
/// caller of the family may open-code one — nor the `blocked_in_syscall`
/// publication the syscall variant now performs. Both were caller obligations
/// spread over fifteen sites, which is what made the primitive a guard point
/// anything could bypass by forgetting a post-condition.
///
/// The rule is item-scoped rather than window-scoped: a departure written
/// anywhere in the same function as the blocking call — inside the same
/// `with_scheduler` closure, or a second one after it — reads the same way. A
/// blocking-family definition is exempt because it is the owner, which is also
/// what keeps the departure probe (a family-named boot-test member that plants
/// queue entries on purpose) from being read as a caller.
fn validate_block_family_callers_own_no_departure(
    sources: &[(String, String)],
) -> Result<(), Vec<String>> {
    let mut failures = Vec::new();
    let mut inspected = 0usize;
    for (path, source) in sources {
        let mask = code_mask(source);
        let spans = rendered_item_spans(&item_spans(source, &mask));
        let mut callers: BTreeSet<String> = BTreeSet::new();
        for prefix in BLOCKING_NAME_PREFIXES {
            for offset in method_call_prefix_offsets(source, &mask, prefix) {
                callers.insert(item_path_at(&spans, offset));
            }
        }
        for item in callers {
            if item_path_function_name(&item).is_some_and(|name| {
                BLOCKING_NAME_PREFIXES
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
            }) {
                continue;
            }
            inspected += 1;
            let Some(body) = item_body_for_path(source, &item) else {
                failures.push(format!("{path} :: {item}  (caller body not found)"));
                continue;
            };
            if contains_ready_queue_departure(body) {
                failures.push(format!(
                    "{path} :: {item}  (open-codes the ready-queue departure the primitive owns)"
                ));
            }
            if publishes_blocked_in_syscall(body) {
                failures.push(format!(
                    "{path} :: {item}  (open-codes the syscall-context publication block_current_in_syscall owns)"
                ));
            }
        }
    }
    if inspected == 0 {
        failures.push("no blocking-primitive caller was inspected".to_owned());
    }
    failures.is_empty().then_some(()).ok_or(failures)
}

fn validate_opaque_thread_state_stores(
    sources: &[(String, String)],
) -> Result<(), Vec<String>> {
    validate_census(
        &census(sources, opaque_thread_state_store_offsets),
        OPAQUE_THREAD_STATE_STORES,
    )
}

/// Struct-literal `state:` fields whose value is a `ThreadState` path, tagged
/// with the variant. This is the construction shape: the byte before the path
/// is `:`, not `=`, so census A cannot see it, and there is no `.state =` field
/// store, so census B cannot either. A field *declaration* (`state: ThreadState`)
/// carries no variant and is excluded by requiring the `::` that makes the value
/// a path.
fn thread_state_construction_offsets(source: &str, mask: &[bool]) -> Vec<(usize, String)> {
    let bytes = source.as_bytes();
    let mut matches: Vec<(usize, String)> = Vec::new();
    for spelling in thread_state_spellings(source, mask) {
        for offset in identifier_offsets(source, mask, &spelling) {
            let Some(first) = next_code(source, mask, offset + spelling.len()) else {
                continue;
            };
            if bytes[first] != b':' {
                continue;
            }
            let Some(second) = next_code(source, mask, first + 1) else {
                continue;
            };
            if bytes[second] != b':' {
                continue;
            }
            let Some(variant_start) = next_code(source, mask, second + 1) else {
                continue;
            };
            let variant = identifier_beginning_at(source, mask, variant_start);
            if variant.is_empty() {
                continue;
            }
            // The field name sits immediately before the whole path expression,
            // so the qualified spelling is covered the same way census A covers
            // it. `previous_code` of the `:` is the last byte of the field name.
            let start = path_expression_start(source, mask, offset);
            let Some(colon) = previous_code(source, mask, start) else {
                continue;
            };
            if bytes[colon] != b':' || !preceded_by_keyword(source, mask, colon, "state") {
                continue;
            }
            matches.push((offset, variant.to_owned()));
        }
    }
    matches.sort_unstable();
    matches.dedup();
    matches
}

fn validate_thread_state_constructions(
    sources: &[(String, String)],
) -> Result<(), Vec<String>> {
    validate_census(
        &census_tagged(sources, thread_state_construction_offsets),
        THREAD_STATE_CONSTRUCTIONS,
    )
}

fn validate_thread_state_aliases(sources: &[(String, String)]) -> Result<(), Vec<String>> {
    validate_census(
        &census(sources, thread_state_alias_offsets),
        THREAD_STATE_ALIASES,
    )
}

/// Writes that put a row in a thread group: `thread_group_id = X` for any X
/// but `None`, whether `Some(..)` or a conditional such as `.then_some(..)`.
fn group_join_writes(source: &str, mask: &[bool]) -> Vec<usize> {
    const WRITE: &str = "thread_group_id = ";
    code_offsets(source, mask, WRITE)
        .into_iter()
        .filter(|&at| !source[at + WRITE.len()..].starts_with("None"))
        .collect()
}

fn validate_group_writes(sources: &[(String, String)]) -> Result<(), Vec<String>> {
    validate_census(
        &census(sources, |source, mask| group_join_writes(source, mask)),
        THREAD_GROUP_WRITES,
    )
}

fn validate_init_group_refusal_consultations(
    sources: &[(String, String)],
) -> Result<(), Vec<String>> {
    validate_census(
        &census(sources, |source, mask| {
            call_offsets(source, mask, "refuses_init_group_clone")
        }),
        INIT_GROUP_REFUSAL_CONSULTATIONS,
    )
}

fn validate_designated_init_reads(
    sources: &[(String, String)],
) -> Result<(), Vec<String>> {
    validate_census(
        &census(sources, |source, mask| {
            call_offsets(source, mask, "designated_init")
        }),
        DESIGNATED_INIT_READS,
    )
}

fn validate_init_group_refusal_ordering(clone: &str) -> Result<(), ()> {
    let body = function_body(clone, "sys_clone_thread");
    let mask = code_mask(body);
    let effective_group = code_offsets(body, &mask, "thread_group_id.unwrap_or(");
    let refusal = call_offsets(body, &mask, "refuses_init_group_clone");
    let allocation = call_offsets(body, &mask, "allocate_pid");

    (effective_group.len() == 1
        && refusal.len() == 1
        && allocation.len() == 1
        && effective_group[0] < refusal[0]
        && refusal[0] < allocation[0])
        .then_some(())
        .ok_or(())
}

fn validate_init_group_refusal_oracle_pins(
    sources: &[(String, String)],
) -> Result<(), ()> {
    let registry = source(sources, "kernel/src/test_framework/registry.rs");
    let registry_mask = code_mask(registry);
    let registrations =
        identifier_offsets(registry, &registry_mask, "init_group_refusal_oracle_test");
    if registrations.len() != 1 || registry.contains("init_group_refusal_oracle_test as") {
        return Err(());
    }
    let test_def = enclosing_test_def(registry, &registry_mask, registrations[0]).ok_or(())?;
    if !test_def.contains("name: \"init_group_refusal_oracle\"")
        || !test_def.contains("arch: Arch::Aarch64")
        || !test_def.contains("stage: TestStage::PostScheduler")
    {
        return Err(());
    }

    let main = source(sources, "kernel/src/main.rs");
    (code_offsets(
        main,
        &code_mask(main),
        "teardown::run_x86_init_group_refusal_gate();",
    )
    .len()
        == 1)
        .then_some(())
        .ok_or(())
}

const P5B_GATE_SCRIPT_PATHS: [&str; 5] = [
    "docker/qemu/run-aarch64-boot-test-strict.sh",
    "docker/qemu/run-aarch64-boot-test-native.sh",
    "docker/qemu/run-aarch64-full-test.sh",
    "docker/qemu/run-x86-boot-tests.sh",
    "docker/qemu/run-aarch64-service-sequence-gate.sh",
];
const MIN_SERVICE_SEQUENCE_BUCKET_ARMS: usize = 9;

fn p5b_gate_script_sources() -> Vec<(String, String)> {
    P5B_GATE_SCRIPT_PATHS
        .iter()
        .map(|path| ((*path).to_owned(), repo_text(path)))
        .collect()
}

fn shell_arithmetic_sum_terms<'a>(source: &'a str, assignment: &str) -> Option<BTreeSet<&'a str>> {
    let prefix = format!("{assignment}=$((");
    let mut expressions = source.match_indices(&prefix).filter_map(|(offset, _)| {
        let tail = &source[offset + prefix.len()..];
        tail.find("))").map(|end| &tail[..end])
    });
    let expression = expressions.next()?;
    if expressions.next().is_some() {
        return None;
    }
    Some(
        expression
            .split('+')
            .map(str::trim)
            .filter(|term| !term.is_empty())
            .collect(),
    )
}

fn validate_p5b_gate_script_pins(
    scripts: &[(String, String)],
) -> Result<(), Vec<String>> {
    let mut failures = Vec::new();
    let aarch64_literal = "INIT_GROUP_REFUSAL_ORACLE_LITERAL='[INIT_GROUP_REFUSAL_ORACLE:aarch64:none_probes=3:none_refusals=0:init_refused=1:alias_refused=1:alias_pid_refused=0:nonit_probes=2:nonit_refusals=0:rows_delta=0:refusal_counter_delta=0:designation_residual=0:balance=0]'";
    let x86_literal = "INIT_GROUP_REFUSAL_ORACLE_LITERAL='[INIT_GROUP_REFUSAL_ORACLE:x86:none_probes=3:none_refusals=0:init_refused=1:alias_refused=1:alias_pid_refused=0:nonit_probes=2:nonit_refusals=0:rows_delta=0:refusal_counter_delta=0:designation_residual=0:balance=0]'";
    let early = "[INIT_GROUP_REFUSAL:aarch64:phase=early:probe1=-22:probe2=-22:expected=-22]";
    let early_walk = "^\\[INIT_GROUP_WALK:aarch64:rows=[0-9]+:init_tgid_rows=1:foreign_tgid_rows=0:refused=2:verdict=PASS\\]$";
    let quiesce = "[INIT_GROUP_REFUSAL:aarch64:phase=quiesce:probe1=-22:probe2=-22:expected=-22]";
    let quiesce_walk = "^\\[INIT_GROUP_WALK:aarch64:rows=[0-9]+:init_tgid_rows=1:foreign_tgid_rows=0:refused=4:verdict=PASS\\]$";

    for path in [
        "docker/qemu/run-aarch64-boot-test-strict.sh",
        "docker/qemu/run-aarch64-boot-test-native.sh",
    ] {
        let script = source(scripts, path);
        for pin in [
            aarch64_literal,
            "grep -qF -x \"$INIT_GROUP_REFUSAL_ORACLE_LITERAL\"",
            early,
            early_walk,
            "[INIT_GROUP_WALK:.*verdict=FAIL",
            "[INIT_GROUP_CHILD_RAN]",
            "pins the early probe",
        ] {
            check(
                &mut failures,
                &format!("{path} lost P5b pin {pin}"),
                script.contains(pin),
            );
        }
        for pin in [aarch64_literal, early, early_walk, "verdict=FAIL", "[INIT_GROUP_CHILD_RAN]"] {
            check(
                &mut failures,
                &format!("{path} P5b pin count changed for {pin}"),
                script.matches(pin).count() == 1,
            );
        }
    }

    let full = source(scripts, "docker/qemu/run-aarch64-full-test.sh");
    let oracle = "[INIT_GROUP_REFUSAL_ORACLE:aarch64:none_probes=3:none_refusals=0:init_refused=1:alias_refused=1:alias_pid_refused=0:nonit_probes=2:nonit_refusals=0:rows_delta=0:refusal_counter_delta=0:designation_residual=0:balance=0]";
    check(
        &mut failures,
        "run-aarch64-full-test.sh lost the Phase 1 oracle pin",
        full.matches(oracle).count() == 1,
    );
    match (
        full.find("# --- Phase 1e:"),
        full.find("# --- Phase 2: Verify services"),
    ) {
        (Some(phase_1e), Some(phase_2)) if phase_1e < phase_2 => {
            let phase = &full[phase_1e..phase_2];
            for pin in [
                "Phase 1e: init-group refusal whole-boot assertion",
                "for i in $(seq 1 30); do",
                "sleep 2",
                quiesce,
                quiesce_walk,
                "INIT_GROUP_WALK_ROWS_FLOOR=8",
                "[ \"$INIT_GROUP_WALK_ROWS\" -lt \"$INIT_GROUP_WALK_ROWS_FLOOR\" ]",
                "[INIT_GROUP_WALK:.*verdict=FAIL",
                "[INIT_GROUP_CHILD_RAN]",
                "Observed: $INIT_GROUP_WALK_LINE",
            ] {
                check(
                    &mut failures,
                    &format!("run-aarch64-full-test.sh Phase 1e lost P5b pin {pin}"),
                    phase.contains(pin),
                );
            }
        }
        _ => failures.push("Phase 1e moved behind the boot-tests-only exit boundary".to_owned()),
    }

    let x86 = source(scripts, "docker/qemu/run-x86-boot-tests.sh");
    for pin in [
        x86_literal,
        "TEST:process:init_group_refusal_oracle:PASS",
        "grep -qF \"$INIT_GROUP_REFUSAL_ORACLE_LITERAL\"",
        "INIT_GROUP_WALK_COUNT=$(awk",
        "test \"$INIT_GROUP_WALK_COUNT\" -eq 0",
        "x86 has no production designated init",
    ] {
        check(
            &mut failures,
            &format!("run-x86-boot-tests.sh lost P5b pin {pin}"),
            x86.contains(pin),
        );
    }
    check(
        &mut failures,
        "x86 init-group refusal PASS poll/count pair changed",
        x86.matches("TEST:process:init_group_refusal_oracle:PASS")
            .count()
            == 2,
    );
    check(
        &mut failures,
        "x86 init-group refusal literal definition count changed",
        x86.matches(x86_literal).count() == 1,
    );

    let service = source(
        scripts,
        "docker/qemu/run-aarch64-service-sequence-gate.sh",
    );
    for pin in [
        quiesce,
        quiesce_walk,
        "[INIT_GROUP_WALK:.*verdict=FAIL",
        "[INIT_GROUP_CHILD_RAN]",
        "CLASS_BUCKET=\"P5B\"",
        "TOTAL_P5B=0",
        "P5B) count_p5b=$((count_p5b + 1)) ;;",
        "CLASS_BUCKET=\"DATA_ABORT\"",
        "EL1 data abort (#596)",
        "TOTAL_DATA_ABORT=0",
        "DATA_ABORT) count_data_abort=$((count_data_abort + 1)) ;;",
        "quiesce_rows_floor=8",
        "[ \"$quiesce_rows\" -lt \"$quiesce_rows_floor\" ]",
        "TOTAL_P5B=$((TOTAL_P5B + count_p5b))",
        "TOTAL_DATA_ABORT=$((TOTAL_DATA_ABORT + count_data_abort))",
        "P5b whole-boot-walk denominator",
    ] {
        check(
            &mut failures,
            &format!("run-aarch64-service-sequence-gate.sh lost P5b pin {pin}"),
            service.contains(pin),
        );
    }

    let run_profile = service
        .split_once("run_profile() {")
        .and_then(|(_, tail)| tail.split_once("\n}\n").map(|(body, _)| body));
    check(
        &mut failures,
        "run-aarch64-service-sequence-gate.sh lost the run_profile body",
        run_profile.is_some(),
    );
    let profile_fail_conditions = run_profile
        .map(|body| {
            body.lines()
                .map(str::trim)
                .filter(|line| {
                    line.starts_with("if [ \"$count_") && line.ends_with("; then")
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    check(
        &mut failures,
        "run-aarch64-service-sequence-gate.sh run_profile per-profile FAIL condition is not unique",
        profile_fail_conditions.len() == 1,
    );
    let profile_fail_condition = profile_fail_conditions.first().copied().unwrap_or("");
    // A whole-condition literal made tightening the gate by adding a bucket look like a regression.
    for term in ["[ \"$count_p5b\" -ne 0 ]", "[ \"$count_data_abort\" -ne 0 ]"] {
        check(
            &mut failures,
            &format!(
                "run-aarch64-service-sequence-gate.sh per-profile FAIL condition lost {term}"
            ),
            profile_fail_condition.contains(term),
        );
    }
    let classifier_dispatch = run_profile.and_then(|body| {
        body.split_once("case \"$CLASS_BUCKET\" in")
            .and_then(|(_, tail)| tail.split_once("esac").map(|(dispatch, _)| dispatch))
    });
    check(
        &mut failures,
        "run-aarch64-service-sequence-gate.sh lost the run_profile CLASS_BUCKET dispatch",
        classifier_dispatch.is_some(),
    );

    let bucket_arms = classifier_dispatch
        .map(|dispatch| {
            dispatch
                .lines()
                .filter_map(|line| {
                    let line = line.trim();
                    if line.starts_with('#') {
                        return None;
                    }
                    let (bucket, update) = line.split_once(')')?;
                    let bucket = bucket.trim();
                    let update = update.trim();
                    (!bucket.is_empty()
                        && bucket != "*"
                        && !bucket.bytes().any(|byte| byte.is_ascii_whitespace())
                        && update.ends_with(";;"))
                    .then_some((bucket, update))
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    check(
        &mut failures,
        "run-aarch64-service-sequence-gate.sh CLASS_BUCKET arm census is empty",
        !bucket_arms.is_empty(),
    );
    check(
        &mut failures,
        &format!(
            "run-aarch64-service-sequence-gate.sh CLASS_BUCKET arm census fell below {MIN_SERVICE_SEQUENCE_BUCKET_ARMS}"
        ),
        bucket_arms.len() >= MIN_SERVICE_SEQUENCE_BUCKET_ARMS,
    );

    let mut bucket_counters = Vec::new();
    for (bucket, update) in bucket_arms {
        let counter = update
            .split_once('=')
            .map(|(counter, _)| counter.trim())
            .filter(|counter| {
                counter
                    .strip_prefix("count_")
                    .is_some_and(|suffix| {
                        !suffix.is_empty()
                            && suffix
                                .bytes()
                                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                    })
            });
        match counter {
            Some(counter) => bucket_counters.push((bucket, counter)),
            None => failures.push(format!(
                "run-aarch64-service-sequence-gate.sh bucket {bucket} arm does not name a count_* counter"
            )),
        }
    }

    let census_terms = run_profile.and_then(|body| shell_arithmetic_sum_terms(body, "census_sum"));
    check(
        &mut failures,
        "run-aarch64-service-sequence-gate.sh lost the census_sum arithmetic expression",
        census_terms.is_some(),
    );
    let total_terms = shell_arithmetic_sum_terms(service, "TOTAL_SUM");
    check(
        &mut failures,
        "run-aarch64-service-sequence-gate.sh lost the TOTAL_SUM arithmetic expression",
        total_terms.is_some(),
    );

    for (bucket, counter) in bucket_counters {
        if !census_terms
            .as_ref()
            .is_some_and(|terms| terms.contains(counter))
        {
            failures.push(format!(
                "run-aarch64-service-sequence-gate.sh bucket {bucket} counter {counter} is missing from census_sum"
            ));
        }
        let total_counter = format!(
            "TOTAL_{}",
            counter
                .strip_prefix("count_")
                .expect("validated classifier counter")
                .to_ascii_uppercase()
        );
        if !total_terms
            .as_ref()
            .is_some_and(|terms| terms.contains(total_counter.as_str()))
        {
            failures.push(format!(
                "run-aarch64-service-sequence-gate.sh bucket {bucket} counter {total_counter} is missing from TOTAL_SUM"
            ));
        }
    }

    for (counter, total_counter) in [
        ("count_p5b", "TOTAL_P5B"),
        ("count_data_abort", "TOTAL_DATA_ABORT"),
    ] {
        check(
            &mut failures,
            &format!(
                "run-aarch64-service-sequence-gate.sh lost explicit P5b subject counter {counter} from census_sum"
            ),
            census_terms
                .as_ref()
                .is_some_and(|terms| terms.contains(counter)),
        );
        check(
            &mut failures,
            &format!(
                "run-aarch64-service-sequence-gate.sh lost explicit P5b subject counter {total_counter} from TOTAL_SUM"
            ),
            total_terms
                .as_ref()
                .is_some_and(|terms| terms.contains(total_counter)),
        );
    }

    failures.is_empty().then_some(()).ok_or(failures)
}

const KSTACK_GATE_SCRIPT_PATHS: [&str; 4] = [
    "docker/qemu/run-x86-boot-tests.sh",
    "docker/qemu/run-aarch64-full-test.sh",
    "docker/qemu/run-aarch64-boot-test-strict.sh",
    "docker/qemu/run-aarch64-boot-test-native.sh",
];

fn kstack_gate_script_sources() -> Vec<(String, String)> {
    KSTACK_GATE_SCRIPT_PATHS
        .iter()
        .map(|path| ((*path).to_owned(), repo_text(path)))
        .collect()
}

fn validate_kstack_gate_script_pins(
    scripts: &[(String, String)],
) -> Result<(), Vec<String>> {
    let mut failures = Vec::new();
    let injected = "[CREATION_LOCK_ORDER:INJECTED:PM_HELD]";
    let violation = "[CREATION_LOCK_ORDER:VIOLATION:PM_HELD]";
    let x86_owner_pattern = "KSTACK_OWNER_ORACLE_PATTERN='\\[KSTACK_OWNER_ORACLE:x86:creation_rows=1000:creation_owned=1000:one_owner=1000:two_owner=0:zero_owner=0:fork_rows=2:fork_owned=2:slot_returns_exact_one=2:slot_alloc_delta=[1-9][0-9]*:slot_free_delta=[1-9][0-9]*:slot_balance=-?[0-9]+:cohort_enrolled=1000:cohort_returned=1000:cohort_double_return=0:foreign_alloc_delta=[0-9]+:foreign_returned=[0-9]+:frames_mapped_delta=[1-9][0-9]*:frames_released_delta=[1-9][0-9]*:frame_balance=-?[0-9]+:frame_used_delta=[0-9]+:frame_used_bounded=1:live_checks=[1-9][0-9]*:live_refusals_production=0:live_refusals_injected=1:drop_refused_live=0:pte_overwrite_refusals=0:pub_pooled=[1-9][0-9]*:pub_sched_owned=[1-9][0-9]*:pub_row_residual=0:pub_unowned=0:classifier_sched_owned=1:classifier_row_residual=1:classifier_unowned=1:classifier_not_pooled=1:sched_publications=[1-9][0-9]*:sched_pm_held_production=0:sched_pm_held_injected=1:reconciliation_diff=-?[0-9]+:reconciliation_skew_bound=[0-9]+:balance=0\\]'";
    let aarch64_owner_pattern = "KSTACK_OWNER_ORACLE_PATTERN='^\\[KSTACK_OWNER_ORACLE:aarch64:creation_rows=1000:creation_owned=1000:one_owner=1000:two_owner=0:zero_owner=0:fork_rows=1:fork_owned=1:slot_returns_exact_one=1:slot_alloc_delta=[1-9][0-9]*:slot_free_delta=[1-9][0-9]*:slot_balance=-?[0-9]+:cohort_enrolled=1000:cohort_returned=1000:cohort_double_return=0:foreign_alloc_delta=[0-9]+:foreign_returned=[0-9]+:frames_mapped_delta=[1-9][0-9]*:frames_released_delta=[1-9][0-9]*:frame_balance=-?[0-9]+:frame_used_delta=[0-9]+:frame_used_bounded=1:live_checks=[1-9][0-9]*:live_refusals_production=0:live_refusals_injected=1:drop_refused_live=0:pte_overwrite_refusals=0:pub_pooled=[1-9][0-9]*:pub_sched_owned=[1-9][0-9]*:pub_row_residual=0:pub_unowned=0:classifier_sched_owned=1:classifier_row_residual=1:classifier_unowned=1:classifier_not_pooled=1:sched_publications=[1-9][0-9]*:sched_pm_held_production=0:sched_pm_held_injected=1:reconciliation_diff=-?[0-9]+:reconciliation_skew_bound=[0-9]+:balance=0\\]$'";
    let kstack_quiesce_leak_pattern = "KSTACK_QUIESCE_LEAK_PATTERN='\\[KSTACK_QUIESCE_LEAK:baseline_outstanding=[0-9]+:outstanding=[0-9]+:leaked=0\\]'";

    let x86 = source(scripts, "docker/qemu/run-x86-boot-tests.sh");
    for pin in [
        "grep -qE \"$KSTACK_OWNER_ORACLE_PATTERN\"",
        "grep -h -E -c \"$KSTACK_OWNER_ORACLE_PATTERN\"",
        "KSTACK_OWNER_LINE=$(grep -hE \"$KSTACK_OWNER_ORACLE_PATTERN\"",
        "echo \"$KSTACK_OWNER_LINE\"",
        "grep -qF '[CREATION_LOCK_ORDER:VIOLATION'",
        "grep -qF \"$CREATION_LOCK_ORDER_INJECTED_LITERAL\"",
        "grep -h -F -c \"$CREATION_LOCK_ORDER_INJECTED_LITERAL\"",
        "grep -h -F -c \"$CREATION_LOCK_ORDER_VIOLATION_LITERAL\"",
        "grep -qE \"$KSTACK_QUIESCE_LEAK_PATTERN\"",
        "grep -h -E -c \"$KSTACK_QUIESCE_LEAK_PATTERN\"",
        injected,
        violation,
    ] {
        check(
            &mut failures,
            &format!("run-x86-boot-tests.sh lost kernel-stack gate pin {pin}"),
            x86.contains(pin),
        );
    }
    check(
        &mut failures,
        "run-x86-boot-tests.sh kernel-stack owner pattern changed",
        x86.matches(x86_owner_pattern).count() == 1,
    );
    check(
        &mut failures,
        "run-x86-boot-tests.sh kernel-stack quiesce leak pattern changed",
        x86.matches(kstack_quiesce_leak_pattern).count() == 1,
    );
    check(
        &mut failures,
        "run-x86-boot-tests.sh lost strict quiesce leak exact-count check",
        x86.contains(
            "test \"$(grep -h -E -c \"$KSTACK_QUIESCE_LEAK_PATTERN\" \\\n        \"$OUTPUT_DIR\"/serial_*.txt | awk '{ total += $1 } END { print total + 0 }')\" -eq 1",
        ),
    );
    let exec_detach = x86
        .lines()
        .find(|line| line.starts_with("EXEC_DETACH_ORACLE_LITERAL="))
        .unwrap_or_default();
    check(
        &mut failures,
        "x86 EXEC_DETACH_ORACLE pin lost kstack_frames_released",
        exec_detach.contains("kstack_frames_released="),
    );
    let retire_cohort = x86
        .lines()
        .find(|line| line.starts_with("PT_COHORT_LITERAL="))
        .unwrap_or_default();
    check(
        &mut failures,
        "x86 PT_RETIRE_COHORT pin lost kstack_returns",
        retire_cohort.contains("[PT_RETIRE_COHORT:x86:")
            && retire_cohort.contains("kstack_returns="),
    );

    let full = source(scripts, "docker/qemu/run-aarch64-full-test.sh");
    for pin in [
        "grep -Eq \"$KSTACK_OWNER_ORACLE_PATTERN\"",
        "grep -qF '[CREATION_LOCK_ORDER:VIOLATION'",
        "Creation lock-order violation",
        "grep -Fxc \"$CREATION_LOCK_ORDER_INJECTED_LITERAL\"",
        injected,
        violation,
    ] {
        check(
            &mut failures,
            &format!("run-aarch64-full-test.sh lost kernel-stack gate pin {pin}"),
            full.contains(pin),
        );
    }
    check(
        &mut failures,
        "run-aarch64-full-test.sh kernel-stack owner pattern changed",
        full.matches(aarch64_owner_pattern).count() == 1,
    );

    for path in [
        "docker/qemu/run-aarch64-boot-test-strict.sh",
        "docker/qemu/run-aarch64-boot-test-native.sh",
    ] {
        let script = source(scripts, path);
        for pin in [
            "grep -qE \"\\[CREATION_LOCK_ORDER:VIOLATION\"",
            "Creation lock-order violation",
            violation,
        ] {
            check(
                &mut failures,
                &format!("{path} lost creation lock-order violation pin {pin}"),
                script.contains(pin),
            );
        }
    }

    failures.is_empty().then_some(()).ok_or(failures)
}

fn clear_child_tid_read_offsets(source: &str, mask: &[bool]) -> Vec<usize> {
    let assignments = assignment_offsets(source, mask, "clear_child_tid");
    identifier_offsets(source, mask, "clear_child_tid")
        .into_iter()
        .filter(|offset| {
            previous_code(source, mask, *offset)
                .is_some_and(|previous| source.as_bytes()[previous] == b'.')
                && !assignments.contains(offset)
        })
        .collect()
}

fn validate_clear_child_tid_exit_paths(
    sources: &[(String, String)],
) -> Result<(), Vec<String>> {
    let reads = census(sources, clear_child_tid_read_offsets);
    let mut failures = Vec::new();
    record(
        &mut failures,
        "clear_child_tid exit readers",
        validate_census(&reads, CLEAR_CHILD_TID_EXIT_SITES),
    );

    for (path, item, _) in CLEAR_CHILD_TID_EXIT_SITES {
        let name = item.strip_prefix("fn ").expect("function census anchor");
        let body = function_body(source(sources, path), name);
        let mask = code_mask(body);
        let read = clear_child_tid_read_offsets(body, &mask);
        let copy = call_offsets(body, &mask, "copy_to_user");
        let wake = call_offsets(body, &mask, "futex_wake_cleared_tid");
        // DEV-320: the ARM64 exit system call takes the own-exit entry.
        let mut teardown = call_offsets(body, &mask, "handle_thread_exit");
        teardown.extend(call_offsets(body, &mask, "handle_own_exit"));
        let raw_write = call_offsets(body, &mask, "write_volatile");
        let manager = call_offsets(body, &mask, "manager");
        let snapshot_end = code_offsets(body, &mask, "};");
        let code = normalized_code(body);
        if read.len() != 1
            || copy.len() != 1
            || wake.len() != 1
            || teardown.len() != 1
            || !raw_write.is_empty()
            || manager.len() != 1
            || !snapshot_end
                .iter()
                .any(|end| read[0] < *end && *end < copy[0])
            || !code.contains("copy_to_user(tid_addr as *mut u32, &zero);")
            || !code.contains("futex_wake_cleared_tid(tg_id, tid_addr);")
            || !(read[0] < copy[0] && copy[0] < wake[0] && wake[0] < teardown[0])
        {
            failures.push(format!(
                "{path} :: {item} must snapshot clear_child_tid under PROCESS_MANAGER, then copy_to_user and futex-wake before teardown"
            ));
        }
    }

    failures.is_empty().then_some(()).ok_or(failures)
}

fn expected_value_comparison_offsets(source: &str, mask: &[bool]) -> Vec<usize> {
    let bytes = source.as_bytes();
    identifier_offsets(source, mask, "expected_val")
        .into_iter()
        .filter(|offset| {
            let before = previous_code(source, mask, *offset);
            let after = next_code(source, mask, offset + "expected_val".len());
            before.is_some_and(|index| matches!(bytes[index], b'=' | b'!' | b'<' | b'>'))
                || after.is_some_and(|index| matches!(bytes[index], b'=' | b'!' | b'<' | b'>'))
        })
        .collect()
}

fn call_argument<'a>(source: &'a str, mask: &[bool], call: usize, name: &str) -> Option<&'a str> {
    let bytes = source.as_bytes();
    let open = next_code(source, mask, call + name.len())?;
    if bytes.get(open) != Some(&b'(') {
        return None;
    }
    let mut depth = 0usize;
    for close in open..bytes.len() {
        if !mask[close] {
            continue;
        }
        match bytes[close] {
            b'(' => depth += 1,
            b')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&source[open + 1..close]);
                }
            }
            _ => {}
        }
    }
    None
}

/// The futex waits whose user-word check, enqueue and blocked-state publication
/// must be one section under the futex table's lock (#584): `futex_wait`
/// (FUTEX_WAIT) and `futex_wait_until` (FUTEX_WAIT_BITSET).
const FUTEX_WAITS: [&str; 2] = ["futex_wait", "futex_wait_until"];

fn validate_futex_wait_atomicity(sources: &[(String, String)]) -> Result<(), Vec<String>> {
    let futex = source(sources, "kernel/src/syscall/futex.rs");
    let mut failures = Vec::new();
    for name in FUTEX_WAITS {
        let body = function_body(futex, name);
        let mask = code_mask(body);
        // The section that compares the word: the `with_table` call whose
        // closure holds the comparison.
        let sections: Vec<usize> = call_offsets(body, &mask, "with_table")
            .into_iter()
            .filter(|call| {
                call_argument(body, &mask, *call, "with_table").is_some_and(|argument| {
                    !expected_value_comparison_offsets(argument, &code_mask(argument)).is_empty()
                })
            })
            .collect();
        check(
            &mut failures,
            &format!("{name} must compare the user word in exactly one with_table section"),
            sections.len() == 1,
        );
        let Some(section) = sections.first() else {
            continue;
        };
        let argument = call_argument(body, &mask, *section, "with_table").unwrap_or_default();
        let argument_mask = code_mask(argument);
        check(
            &mut failures,
            &format!("{name} must compare the user word exactly once inside its with_table section"),
            expected_value_comparison_offsets(argument, &argument_mask).len() == 1,
        );
        check(
            &mut failures,
            &format!("{name} must enqueue and publish the waiter in the section that compares the word"),
            call_offsets(argument, &argument_mask, "enqueue").len() == 1
                && call_offsets(argument, &argument_mask, "block_current_for_io_with_timeout").len()
                    == 1,
        );
        let before = &body[..*section];
        check(
            &mut failures,
            &format!("{name} must not compare expected_val before its with_table section"),
            expected_value_comparison_offsets(before, &code_mask(before)).is_empty(),
        );
    }
    failures.is_empty().then_some(()).ok_or(failures)
}

fn validate_futex_queue_value_type(sources: &[(String, String)]) -> Result<(), Vec<String>> {
    let futex = source(sources, "kernel/src/syscall/futex.rs");
    let mask = code_mask(futex);
    let declarations = census(
        &[("kernel/src/syscall/futex.rs".to_owned(), futex.to_owned())],
        |source, mask| code_offsets(source, mask, "static FUTEX_QUEUES:"),
    );
    let mut failures = Vec::new();
    record(
        &mut failures,
        "FUTEX_QUEUES declaration shape",
        validate_census(
            &declarations,
            &[("kernel/src/syscall/futex.rs", "", 1)],
        ),
    );
    let declaration = normalized_code(
        &futex[code_offsets(futex, &mask, "static FUTEX_QUEUES:")
            .first()
            .copied()
            .unwrap_or(0)..],
    );
    // Every waiter is in the one table, under its one lock, which indexes
    // each queue by key and each waiting thread by the queue it is on, so a
    // wake, a requeue and a waiter's own departure agree about where it is.
    check(
        &mut failures,
        "FUTEX_QUEUES must be the one Mutex<FutexTable>",
        declaration.contains("static FUTEX_QUEUES: Mutex<FutexTable>"),
    );
    let table = normalized_code(
        &futex[code_offsets(futex, &mask, "struct FutexTable {")
            .first()
            .copied()
            .unwrap_or(0)..],
    );
    check(
        &mut failures,
        "FutexTable must hold the queues by key and the queue each waiter is on",
        table.starts_with(concat!(
            "struct FutexTable { queues: OrderedIndex<FutexKey, VecDeque<Waiter>>, ",
            "queued_on: OrderedIndex<u64, FutexKey>, pi: OrderedIndex<FutexKey, PiState>, ",
            "pi_waiting: OrderedIndex<u64, FutexKey>, pi_owned: OrderedIndex<(u64, FutexKey), ()>, ",
            "pi_granted: OrderedIndex<u64, ()>, }",
        )),
    );
    check(
        &mut failures,
        "FUTEX_QUEUES must not use a bare waiter list",
        !declaration.contains("static FUTEX_QUEUES: Mutex<BTreeMap<FutexKey, Vec")
            && !declaration.contains("static FUTEX_QUEUES: Mutex<OrderedIndex<FutexKey, Vec"),
    );
    failures.is_empty().then_some(()).ok_or(failures)
}

/// The publication primitives whose callers owe preempt discipline. The former
/// `publish_current_io_wait_state` entry is gone with the wrapper it named: its
/// only call site, `WaitQueue::begin_wait`, now reaches the same
/// publication through `block_current_for_io_with_timeout`, which is already
/// listed here — so the census this drives is unchanged, not diminished. The
/// renamed private publisher `block_current_for_io_publish` is deliberately not
/// listed: it is private to `scheduler.rs`, which these sources do not include,
/// so an entry for it would match nothing.
fn sleeping_publication_names() -> [&'static str; 5] {
    [
        "block_current_for_timer",
        "block_current_for_io",
        "block_current_for_io_with_timeout",
        "begin_wait",
        "begin_wait_if",
    ]
}

fn validate_sleeping_preempt_discipline(
    sources: &[(String, String)],
) -> Result<(), Vec<String>> {
    let mut failures = Vec::new();
    let sleeping_calls = census(&sources, |source, mask| {
        sleeping_publication_names()
            .into_iter()
            .flat_map(|name| call_offsets(source, mask, name))
            .collect()
    });
    for ((path, item), _) in sleeping_calls {
        let body = item_body_for_path(source(sources, &path), &item)
            .unwrap_or_else(|| panic!("missing sleeping function item {path} :: {item}"));
        let mask = code_mask(body);
        let publication_offsets: Vec<_> = sleeping_publication_names()
            .into_iter()
            .flat_map(|name| call_offsets(body, &mask, name))
            .collect();
        let mut loops: Vec<_> = ["loop", "while", "for"]
            .into_iter()
            .flat_map(|keyword| identifier_offsets(body, &mask, keyword))
            .collect();
        loops.sort_unstable();
        let Some(first_loop) = loops.first().copied() else {
            continue;
        };
        if !publication_offsets
            .iter()
            .any(|publication| *publication < first_loop)
        {
            continue;
        }
        let enables = call_offsets(body, &mask, "preemption_release");
        let disables = call_offsets(body, &mask, "preemption_hold");
        // Either preemption is enabled for the whole loop, or (#1230: the
        // syscall's preemption_hold stays in force until the loop's signal
        // check has run) the loop enables it around each sleep and disables
        // it again before its next check.
        let around_loop = enables.first().is_some_and(|enable| *enable < first_loop)
            && disables.last().is_some_and(|disable| *disable > first_loop);
        let around_each_sleep = enables
            .iter()
            .any(|enable| *enable > first_loop && disables.iter().any(|disable| disable > enable));
        let disciplined = around_loop || around_each_sleep;
        if !disciplined {
            failures.push(format!(
                "{path} :: {item} must enable preemption before its first sleep loop and disable it after"
            ));
        }
    }
    failures.is_empty().then_some(()).ok_or(failures)
}

/// The functions in futex.rs that hold the futex table's lock: `with_table`,
/// which takes it, and every function that enters a section through it.
fn futex_map_lock_users(sources: &[(String, String)]) -> Vec<(String, String, String)> {
    let futex = source(sources, "kernel/src/syscall/futex.rs");
    let mask = code_mask(futex);
    rendered_item_spans(&item_spans(futex, &mask))
        .into_iter()
        .filter(|(_, _, item)| item.starts_with("fn "))
        .filter_map(|(open, close, item)| {
            let body = &futex[open..=close];
            let body_mask = code_mask(body);
            let locks = !code_offsets(body, &body_mask, "FUTEX_QUEUES.lock()").is_empty()
                || !call_offsets(body, &body_mask, "with_table").is_empty();
            locks.then(|| ("kernel/src/syscall/futex.rs".to_owned(), item, body.to_owned()))
        })
        .collect()
}

/// PROCESS_MANAGER is never held while the futex table is: a table section
/// takes no manager, and the key a section uses (`futex_key`, which takes and
/// releases the manager) is resolved before the section is entered.
fn validate_futex_lock_order(sources: &[(String, String)]) -> Result<(), Vec<String>> {
    let mut failures = Vec::new();
    let mut seen = BTreeSet::new();
    for (path, item, body) in futex_map_lock_users(sources) {
        if !seen.insert(item.to_owned()) {
            continue;
        }
        let mask = code_mask(&body);
        let sections = call_offsets(&body, &mask, "with_table");
        let manager_in_section = sections.iter().any(|section| {
            call_argument(&body, &mask, *section, "with_table").is_some_and(|argument| {
                !identifier_offsets(argument, &code_mask(argument), "manager").is_empty()
            })
        });
        let key_before_section = match (
            call_offsets(&body, &mask, "futex_key").first(),
            sections.first(),
        ) {
            (Some(key), Some(section)) => key < section,
            _ => true,
        };
        if manager_in_section || !key_before_section {
            failures.push(format!(
                "{path} :: {item} must resolve the futex key before entering the table and take no manager inside it"
            ));
        }
    }
    failures.is_empty().then_some(()).ok_or(failures)
}

fn no_logging_offsets(source: &str, mask: &[bool]) -> Vec<usize> {
    ["log::", "serial_println!", "println!", "format!"]
        .into_iter()
        .flat_map(|needle| code_offsets(source, mask, needle))
        .collect()
}

fn validate_futex_wait_wake_logging(sources: &[(String, String)]) -> Result<(), Vec<String>> {
    let mut failures = Vec::new();
    let mut seen = BTreeSet::new();
    for (path, item, body) in futex_map_lock_users(sources) {
        if !seen.insert(item.to_owned()) {
            continue;
        }
        let mask = code_mask(&body);
        if !no_logging_offsets(&body, &mask).is_empty() {
            failures.push(format!("{path} :: {item} must not log on the futex wait/wake path"));
        }
    }

    let waitqueue = source(sources, "kernel/src/task/waitqueue.rs");
    let waitqueue_mask = code_mask(waitqueue);
    for (open, close, item) in rendered_item_spans(&item_spans(waitqueue, &waitqueue_mask)) {
        if !item.starts_with("impl WaitQueue::fn ") {
            continue;
        }
        let name = item.strip_prefix("impl WaitQueue::fn ").unwrap_or_default();
        if !(name.starts_with("begin_wait")
            || name.contains("notify")
            || name.starts_with("take_waiter"))
        {
            continue;
        }
        let body = &waitqueue[open..=close];
        if !no_logging_offsets(body, &code_mask(body)).is_empty() {
            failures.push(format!(
                "kernel/src/task/waitqueue.rs :: {item} must not log on the futex wait/wake path"
            ));
        }
    }
    failures.is_empty().then_some(()).ok_or(failures)
}

fn validate_futex_driver_self_limiting_and_prod_gate(
    driver: &str,
    gate: &str,
    sources: &[(String, String)],
) -> Result<(), Vec<String>> {
    fn split_top_level_commas(arguments: &str) -> Vec<&str> {
        let mask = code_mask(arguments);
        let bytes = arguments.as_bytes();
        let mut start = 0usize;
        let mut paren_depth = 0usize;
        let mut bracket_depth = 0usize;
        let mut brace_depth = 0usize;
        let mut split = Vec::new();

        for index in 0..bytes.len() {
            if !mask[index] {
                continue;
            }
            match bytes[index] {
                b'(' => paren_depth += 1,
                b')' => paren_depth = paren_depth.saturating_sub(1),
                b'[' => bracket_depth += 1,
                b']' => bracket_depth = bracket_depth.saturating_sub(1),
                b'{' => brace_depth += 1,
                b'}' => brace_depth = brace_depth.saturating_sub(1),
                b',' if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 => {
                    split.push(&arguments[start..index]);
                    start = index + 1;
                }
                _ => {}
            }
        }
        let tail = &arguments[start..];
        if !tail.trim().is_empty() {
            split.push(tail);
        }
        split
    }

    let mut failures = Vec::new();
    let main = function_body(driver, "main");
    let main_mask = code_mask(main);
    let calls = call_offsets(main, &main_mask, "futex");
    let mut parsed_calls = Vec::new();
    for call in &calls {
        match call_argument(main, &main_mask, *call, "futex") {
            Some(arguments) => {
                let split = split_top_level_commas(arguments);
                if split.len() != 5 {
                    failures.push(format!(
                        "driver futex call has {} arguments: {}",
                        split.len(),
                        arguments.split_whitespace().collect::<Vec<_>>().join(" ")
                    ));
                }
                parsed_calls.push((*call, split));
            }
            None => failures.push("driver contains an unparseable futex call".to_owned()),
        }
    }

    check(
        &mut failures,
        "every driver futex call must have five arguments",
        parsed_calls.len() == calls.len()
            && parsed_calls
                .iter()
                .all(|(_, arguments)| arguments.len() == 5),
    );

    let wait_calls = parsed_calls
        .iter()
        .filter(|(_, arguments)| {
            arguments
                .get(1)
                .is_some_and(|operation| operation.trim() == "FUTEX_WAIT")
        })
        .collect::<Vec<_>>();
    check(
        &mut failures,
        "driver must retain at least two FUTEX_WAIT calls",
        wait_calls.len() >= 2,
    );
    check(
        &mut failures,
        "every driver FUTEX_WAIT must carry a nonzero timeout pointer",
        wait_calls.iter().all(|(_, arguments)| {
            arguments
                .get(3)
                .is_some_and(|timeout| timeout.trim() != "0")
        }),
    );

    check(
        &mut failures,
        "the driver's first futex call must be the FUTEX_WAIT probe",
        parsed_calls.first().is_some_and(|(_, arguments)| {
            arguments.len() == 5
                && arguments[1].trim() == "FUTEX_WAIT"
                && arguments[4].trim() == "PROBE"
        }),
    );
    check(
        &mut failures,
        "the seam-absent guard must exit before the driver's second futex call",
        calls.first().zip(calls.get(1)).is_some_and(|(first, second)| {
            let between = &main[*first..*second];
            !code_offsets(between, &code_mask(between), "process::exit(0)").is_empty()
        }),
    );
    check(
        &mut failures,
        "driver must contain exactly one seam-absent marker literal",
        driver
            .matches("[FUTEX_HANDOFF_ORACLE_DRIVER:seam_absent:")
            .count()
            == 1,
    );

    let oracle = source(sources, "kernel/src/syscall/futex_oracle.rs");
    let oracle_mask = code_mask(oracle);
    check(
        &mut failures,
        "kernel futex oracle must define is_probe",
        code_offsets(oracle, &oracle_mask, "fn is_probe(").len() == 1,
    );
    check(
        &mut failures,
        "kernel futex oracle must define PROBE_ACK",
        typed_u64_constant_definition_offsets(oracle, &oracle_mask, "PROBE_ACK").len() == 1,
    );

    let futex_wait = function_body(source(sources, "kernel/src/syscall/futex.rs"), "futex_wait");
    let futex_wait_mask = code_mask(futex_wait);
    check(
        &mut failures,
        "futex_wait must reference is_probe exactly once",
        identifier_offsets(futex_wait, &futex_wait_mask, "is_probe").len() == 1,
    );
    check(
        &mut failures,
        "futex_wait must reference PROBE_ACK exactly once",
        identifier_offsets(futex_wait, &futex_wait_mask, "PROBE_ACK").len() == 1,
    );

    let production_build_lines = gate
        .lines()
        .filter(|line| {
            line.contains("cargo build") && line.contains("--target aarch64-breenix-kernel.json")
        })
        .collect::<Vec<_>>();
    check(
        &mut failures,
        "production gate must run exactly one soft-float aarch64 kernel build",
        production_build_lines.len() == 1,
    );
    check(
        &mut failures,
        "production gate kernel build must not enable features",
        !production_build_lines.is_empty()
            && production_build_lines
                .iter()
                .all(|line| !line.contains("--features")),
    );
    check(
        &mut failures,
        "production gate must run the durable no-NEON guard",
        gate.contains("scripts/check-kernel-no-neon.sh"),
    );
    check(
        &mut failures,
        "production gate must pin and count the seam-absent timeout marker",
        gate.lines().any(|line| {
            line.trim()
                == "PROD_SEAM_ABSENT_LITERAL='[FUTEX_HANDOFF_ORACLE_DRIVER:seam_absent:probe=-110]'"
        }) && gate.contains("grep -F -c \"$literal\"")
            && gate.contains(
                "PROD_SEAM_ABSENT_COUNT=$(marker_count \"$SERIAL_FILE\" \"$PROD_SEAM_ABSENT_LITERAL\")",
            ),
    );
    check(
        &mut failures,
        "production gate must require the boot_tests-only kernel marker count to be zero",
        gate.lines().any(|line| {
            line.trim() == "KERNEL_ORACLE_LITERAL='[FUTEX_HANDOFF_ORACLE:'"
        }) && gate.contains(
            "KERNEL_ORACLE_COUNT=$(marker_count \"$SERIAL_FILE\" \"$KERNEL_ORACLE_LITERAL\")",
        ) && gate.contains("[ \"$KERNEL_ORACLE_COUNT\" -eq 0 ]"),
    );
    check(
        &mut failures,
        "production gate must pin init resuming after futex_handoff_oracle",
        gate.lines().any(|line| {
            line.trim() == "INIT_EXIT_LITERAL='[init] futex_handoff_oracle exited pid='"
        }) && gate.contains("INIT_EXIT_COUNT=$(marker_count \"$SERIAL_FILE\" \"$INIT_EXIT_LITERAL\")")
            && gate.contains("[ \"$INIT_EXIT_COUNT\" -ge 1 ]"),
    );
    check(
        &mut failures,
        "production gate must pin sshd reaching its listening state",
        gate.lines()
            .any(|line| line.trim() == "SSHD_LITERAL='sshd: listening'")
            && gate.contains("SSHD_COUNT=$(marker_count \"$SERIAL_FILE\" \"$SSHD_LITERAL\")")
            && gate.contains("[ \"$SSHD_COUNT\" -ge 1 ]"),
    );

    failures.is_empty().then_some(()).ok_or(failures)
}

fn validate_futex_oracle_marker_and_gate_pins(
    sources: &[(String, String)],
) -> Result<(), Vec<String>> {
    let oracle = source(sources, "kernel/src/syscall/futex_oracle.rs");
    let oracle_sites = census(
        &[("kernel/src/syscall/futex_oracle.rs".to_owned(), oracle.to_owned())],
        |source, mask| identifier_offsets(source, mask, "serial_println"),
    );
    let mut failures = Vec::new();
    record(
        &mut failures,
        "futex oracle marker emission shape",
        validate_census(
            &oracle_sites,
            &[("kernel/src/syscall/futex_oracle.rs", "fn report", 1)],
        ),
    );
    check(
        &mut failures,
        "futex oracle must emit the exact marker prefix",
        oracle.matches("[FUTEX_HANDOFF_ORACLE:").count() == 1,
    );
    check(
        &mut failures,
        "futex oracle must report the measured stage3 elapsed milliseconds",
        oracle.contains("stage3_elapsed_ok={}:stage3_elapsed_ms={}:"),
    );

    for path in [
        "docker/qemu/run-aarch64-full-test.sh",
        "docker/qemu/run-aarch64-boot-test-strict.sh",
        "docker/qemu/run-aarch64-service-sequence-gate.sh",
        "docker/qemu/run-x86-boot-tests.sh",
    ] {
        let gate = repo_text(path);
        let pins_marker = gate.contains("[FUTEX_HANDOFF_ORACLE:");
        let pins_with_grep = gate.contains("grep") && gate.contains("FUTEX_HANDOFF_ORACLE");
        let pins_measured_elapsed = gate.contains("stage3_elapsed_ms=[0-9]+");
        let futex_pattern = gate
            .lines()
            .find(|line| line.starts_with("FUTEX_HANDOFF_ORACLE_PATTERN="))
            .unwrap_or("");
        let pins_substring_ere = futex_pattern.contains("FUTEX_HANDOFF_ORACLE_PATTERN='\\[")
            && futex_pattern.contains(":balance=0\\]'")
            && !futex_pattern.contains("FUTEX_HANDOFF_ORACLE_PATTERN='^\\[")
            && !futex_pattern.contains("\\]$'")
            && (gate.contains("grep -qE") || gate.contains("grep -h -E"));
        check(
            &mut failures,
            &format!("{path} must grep for the futex oracle marker"),
            pins_marker && pins_with_grep,
        );
        check(
            &mut failures,
            &format!("{path} must pin only the measured futex elapsed field as variable"),
            pins_measured_elapsed && pins_substring_ere,
        );
    }
    failures.is_empty().then_some(()).ok_or(failures)
}

/// #627: the oracle's elapsed measurement must be anchored to the same clock
/// read futex.rs used to compute the deadline (base_ns), not to a fresh read
/// taken inside record_arm itself. A fresh internal read is the regression
/// this catches -- it understated stage3's elapsed time by whatever this
/// call site had already spent on process-manager lookups, making
/// stage3_elapsed_ok read 0 on waits that were never actually short.
/// claim-lint:ok: #627 -- reddened by the deliberately-broken-variants mutation
/// leg two functions below (`record_arm base_ns anchor`), not asserted here.
fn validate_futex_oracle_record_arm_anchor(sources: &[(String, String)]) -> Result<(), Vec<String>> {
    let oracle = source(sources, "kernel/src/syscall/futex_oracle.rs");
    let mut failures = Vec::new();
    check(
        &mut failures,
        "record_arm must accept the #627 base_ns: u64 anchor parameter",
        oracle.contains(
            "pub fn record_arm(stage: Stage, tg_id: u64, uaddr: u64, base_ns: u64) -> u64",
        ),
    );

    let record_arm = function_body(oracle, "record_arm");
    for stage_arm_ns in ["STAGE1_ARM_NS", "STAGE2_ARM_NS", "STAGE3_ARM_NS"] {
        check(
            &mut failures,
            &format!(
                "record_arm must anchor {stage_arm_ns} to base_ns, not a fresh internal read"
            ),
            record_arm.contains(&format!("{stage_arm_ns}.store(base_ns, Ordering::Release)")),
        );
    }
    check(
        &mut failures,
        "record_arm's own backstop deadline must stay computed from its own clock read          (#627 anchors only the oracle's reporting, never the futex deadline arithmetic)",
        record_arm.contains("started_at.saturating_add(BACKSTOP_NS)"),
    );

    let futex = source(sources, "kernel/src/syscall/futex.rs");
    let futex_wait = function_body(futex, "futex_wait");
    check(
        &mut failures,
        "futex_wait must call record_arm with an explicit base_ns argument",
        futex_wait.contains("crate::syscall::futex_oracle::record_arm(stage, tg_id, uaddr, base_ns)"),
    );

    failures.is_empty().then_some(()).ok_or(failures)
}

fn validate_exit_sgi_is_teardown_only(sources: &[(String, String)]) -> Result<(), ()> {
    let scheduler = source(sources, "kernel/src/task/scheduler.rs");
    (scheduler.contains("fn send_exit_expedite_sgi(")
        && scheduler.contains("fn send_resched_ipi(")
        && scheduler.contains("fn send_resched_ipi_to_cpu(")
        && function_body(scheduler, "send_exit_expedite_sgi").contains("EXIT_SGI_SENT")
        && !function_body(scheduler, "send_resched_ipi").contains("EXIT_SGI_SENT")
        && !function_body(scheduler, "send_resched_ipi_to_cpu").contains("EXIT_SGI_SENT"))
    .then_some(())
    .ok_or(())
}

/// Each use of the static `name` in `module` lies in one of
/// `allowed_functions`, or is the allocator's own declaration of it.
fn validate_static_capabilities(
    path: &str,
    module: &str,
    name: &str,
    allowed_functions: &[&str],
) -> Result<(), ()> {
    let mask = code_mask(module);
    let spans = allowed_functions
        .iter()
        .map(|function| function_span(module, function))
        .collect::<Vec<_>>();
    let declaration = (path == "kernel/src/memory/frame_allocator.rs")
        .then(|| module.find(&format!("static {name}:")))
        .flatten();
    for offset in identifier_offsets(module, &mask, name) {
        if declaration == Some(offset.saturating_sub("static ".len())) {
            continue;
        }
        if !spans.iter().any(|span| span.contains(&offset)) {
            eprintln!("{name} capability outside allowed span in {path} at byte {offset}");
            return Err(());
        }
    }
    Ok(())
}

fn validate_frame_return_choke_point(
    sources: &[(String, String)],
) -> Result<(), Vec<String>> {
    let mut failures = Vec::new();

    let mut process_memory_returns = census(sources, |source, mask| {
        call_offsets(source, mask, "deallocate_frame")
    });
    process_memory_returns
        .retain(|(path, _), _| path == "kernel/src/memory/process_memory.rs");
    record(
        &mut failures,
        "process-memory frame returns",
        validate_census(&process_memory_returns, PROCESS_MEMORY_FRAME_RETURNS),
    );

    let definitions = census(sources, |source, mask| {
        definition_offsets(source, mask, "return_lease")
            .into_iter()
            .map(|(_, brace)| brace)
            .collect()
    });
    record(
        &mut failures,
        "return_lease definition",
        validate_census(&definitions, RETURN_LEASE_DEFINITION),
    );

    let return_lease_calls = census(sources, |source, mask| {
        call_offsets(source, mask, "return_lease")
    });
    let mut allowed_return_lease_calls = RETURN_LEASE_PRODUCTION_CALLS.to_vec();
    allowed_return_lease_calls.extend_from_slice(RETURN_LEASE_BOOT_FIXTURE_CALLS);
    record(
        &mut failures,
        "return_lease callers",
        validate_census(&return_lease_calls, &allowed_return_lease_calls),
    );

    // E1-8: the free frames are on the zones' buddy lists and the CPUs' page
    // caches, threaded through the frame metadata. Only KernelZones' `with`
    // names the zone locks, and only KernelCaches' `slot` (and the table's
    // installation) names the page-cache slots, each under its lock with
    // interrupts masked. A frame reaches a list in this file only from
    // return_lease, after its Returned transition, through
    // page_cache_cpu::free; or, not yet claimed, from the zone-seeding, run and
    // block paths; or as a whole block after return_block's two passes.
    let allocator = source(sources, "kernel/src/memory/frame_allocator.rs");
    for (name, allowed) in [
        ("ZONE_LOCKS", &["with"][..]),
        ("PCP_SLOTS", &["slot", "count", "init_cpu_page_caches"][..]),
    ] {
        record_unit(
            &mut failures,
            &format!("allocator {name} capability escaped"),
            validate_static_capabilities("kernel/src/memory/frame_allocator.rs", allocator, name, allowed),
        );
    }
    let zone_with = normalized_code(function_body(allocator, "with"));
    if !(zone_with.contains("let mut zone = if wait { ZONE_LOCKS[id].lock() } else { ZONE_LOCKS[id].try_lock()? };")
        && zone_with.matches("ZONE_LOCKS").count() == 2
        && zone_with.contains("let result = f(&mut zone);")
        && zone_with.contains("ZONE_MIRROR[id].note(&zone);"))
    {
        failures.push("KernelZones lock methods changed".to_owned());
    }
    let mask = code_mask(allocator);
    let frees = code_offsets(allocator, &mask, "page_cache_cpu::free(");
    let returned = function_span(allocator, "return_lease");
    if frees.len() != 1 || !frees.iter().all(|offset| returned.contains(offset)) {
        eprintln!("page_cache_cpu::free is called outside return_lease");
        failures.push("page_cache_cpu::free is called outside return_lease".to_owned());
    }
    for (user, pinned) in [
        ("seed_zones", &["z.buddy.seed(meta, "][..]),
        ("allocate_run", &["z.free_range(meta, base + index + 1, base + count)"][..]),
        ("alloc_pages", &["z.free_range(meta, pfn, pfn + refused)", "z.free_range(meta, pfn + refused + 1, pfn + (1 << order))"][..]),
        ("return_block", &["z.free(meta, pfn, order)"][..]),
    ] {
        let body = function_body(allocator, user);
        if !pinned.iter().all(|call| body.matches(call).count() == 1) {
            eprintln!("zone list user {user} changed its list calls");
            failures.push(format!("zone list user {user} changed its list calls"));
        }
    }
    let zone_writes = ["z.free(", "z.free_range(", "z.buddy.seed(", "z.buddy.free(", ".put("];
    let writers = zone_writes.iter().map(|call| code_offsets(allocator, &mask, call).len()).sum::<usize>();
    if writers != 5 {
        eprintln!("the allocator writes a free list at {writers} sites, not 5");
        failures.push(format!("the allocator writes a free list at {writers} sites, not 5"));
    }
    if !function_body(allocator, "return_block").contains("match meta.return_block(lease) {") {
        failures.push("return_block no longer runs the two-pass block return".to_owned());
    }
    let fixture = source(sources, "kernel/src/memory/frame_allocator_tests.rs");
    for name in ["ZONE_LOCKS", "PCP_SLOTS"] {
        record_unit(
            &mut failures,
            &format!("fixture {name} capability escaped"),
            validate_static_capabilities("kernel/src/memory/frame_allocator_tests.rs", fixture, name, &[]),
        );
    }

    for (path, module) in sources.iter().filter(|(path, _)| {
        path != "kernel/src/memory/frame_allocator.rs"
            && path != "kernel/src/memory/frame_allocator_tests.rs"
    }) {
        let mask = code_mask(module);
        for name in ["ZONE_LOCKS", "PCP_SLOTS", "FREE_FRAMES"] {
            if !identifier_offsets(module, &mask, name).is_empty() {
                eprintln!("unexpected {name} capability in {path}");
                failures.push(format!("unexpected {name} capability in {path}"));
            }
        }
    }
    let process_memory = source(sources, "kernel/src/memory/process_memory.rs");
    let all_returns = code_offsets(process_memory, &code_mask(process_memory), "return_lease(");
    let retire = function_body(process_memory, "retire_bounded");
    let adapter = process_memory
        .split("impl crate::memory::table_reclaim::TableOps for ReclaimTables<'_>")
        .nth(1)
        .expect("live table reclaim adapter");
    let release = function_body(adapter, "release");
    record_unit(
        &mut failures,
        "process-memory return_lease calls escaped retirement and table reclaim",
        (all_returns.len() == 5
            && retire.matches("return_lease(").count() == 2
            && release.matches("return_lease(").count() == 1
            // E1-12: the unlinked frames of a refused construction or
            // preparation (RETURN_LEASE_PRODUCTION_CALLS).
            && process_memory.matches("let _ = return_lease(root_lease);").count() == 1
            && function_body(process_memory, "prepare_user_range")
                .matches("return_lease(")
                .count()
                == 1)
            .then_some(())
            .ok_or(()),
    );

    failures.is_empty().then_some(()).ok_or(failures)
}

fn validate_frame_ledger_hot_paths(sources: &[(String, String)]) -> Result<(), ()> {
    const FORBIDDEN: [&str; 7] = [
        "log::",
        "serial_println!",
        "format!",
        "vec!",
        "Vec::new",
        "Vec::with_capacity",
        "alloc::",
    ];
    let allocator = source(sources, "kernel/src/memory/frame_allocator.rs");
    // E1-8: the claim's refusal count and the zones' and page caches' lock
    // helpers replace claim_frame and with_free_frames.
    const ROOTS: [&str; 9] = [
        "frame_meta",
        "count_refused_claim",
        "counted",
        "return_lease",
        "acquire_leaf_mapping",
        "decref_leaf_mapping",
        "deallocate_leaf_frame",
        "with",
        "frame_ctx",
    ];
    let bodies = module_function_bodies(allocator);
    let reached = transitively_called_functions(allocator, &ROOTS);
    if !ROOTS
        .iter()
        .all(|name| reached.contains(*name) && bodies.contains_key(*name))
    {
        return Err(());
    }
    for name in reached {
        for body in bodies.get(&name).into_iter().flatten() {
            if FORBIDDEN.iter().any(|forbidden| body.contains(forbidden)) {
                return Err(());
            }
        }
    }
    // The metadata module is the lease rules, and the buddy, zones and page
    // caches are the free lists (E1-8): 0 of the 4 modules may log, format
    // or touch the heap.
    for path in [
        "kernel/src/memory/frame_meta.rs",
        "kernel/src/memory/buddy.rs",
        "kernel/src/memory/zone.rs",
        "kernel/src/memory/page_cache_cpu.rs",
    ] {
        let module = normalized_code(source(sources, path));
        if FORBIDDEN.iter().chain(&["Vec<", "Box<", "Box::"]).any(|forbidden| module.contains(forbidden)) {
            return Err(());
        }
    }
    let returned = function_body(allocator, "return_lease");
    for forbidden in ["reserve(", "try_reserve(", "resize(", "with_capacity("] {
        if returned.contains(forbidden) {
            return Err(());
        }
    }
    let retire = returned.find("meta.retire(frame, lease.generation)").ok_or(())?;
    let guard = returned.find("if outcome == ReturnOutcome::Returned {").ok_or(())?;
    let push = returned.find("page_cache_cpu::free(meta, ").ok_or(())?;
    (retire < guard && guard < push).then_some(()).ok_or(())
}

fn validate_frame_ledger_bounded_boot_allocation(sources: &[(String, String)]) -> Result<(), ()> {
    // E1-3: the metadata is carved from the boot range set before the set is
    // published, so no allocation path builds or grows it.
    let metadata = source(sources, "kernel/src/memory/frame_meta.rs");
    let build = function_body(metadata, "build");
    // The last carve comes before the walk that builds the directory, so the
    // walk sees the final set.
    let carve = build.rfind("set.carve(").ok_or(())?;
    let walk = build.find("for range in set.iter()").ok_or(())?;
    let allocator = source(sources, "kernel/src/memory/frame_allocator.rs");
    let x86_init = function_body(allocator, "init");
    let built = x86_init.find("super::frame_meta::build(&mut ranges, &storage)").ok_or(())?;
    let published = x86_init.find("publish(ranges, meta);").ok_or(())?;
    let publish = function_body(allocator, "publish");
    let platform = source(sources, "kernel/src/platform_config.rs");
    let pools = function_body(platform, "frame_pool_over");
    let extended = pools.find("arm64_direct_map::extend(").ok_or(())?;
    let arm_built = pools
        .find("crate::memory::frame_meta::build(&mut ranges, &LiveBootMemory)")
        .ok_or(())?;
    (carve < walk
        && built < published
        && publish.find("FRAME_META.call_once(").ok_or(())?
            < publish.find("MEMORY_INFO.call_once(").ok_or(())?
        && extended < arm_built
        && !allocator.contains("init_frame_ledger")
        && !allocator.contains("BOOTSTRAP_FREE_FRAMES")
        && !allocator.contains("FREE_FRAME_CAPACITY"))
        .then_some(())
        .ok_or(())
}

fn validate_frame_ledger_boot_order(sources: &[(String, String)]) -> Result<(), ()> {
    // E1-3: the metadata exists before the heap, before any page table the
    // kernel builds, and before any process root.
    let memory_init = function_body(source(sources, "kernel/src/memory/mod.rs"), "init");
    let x86_metadata = memory_init
        .find("frame_allocator::init(memory_regions);")
        .ok_or(())?;
    if x86_metadata > memory_init.find("process_memory::init_kernel_page_table();").ok_or(())?
        || x86_metadata > memory_init.rfind("heap::init()").ok_or(())?
        || memory_init[..x86_metadata].contains("ProcessPageTable::new(")
    {
        return Err(());
    }

    let arm_main = function_body(source(sources, "kernel/src/main_aarch64.rs"), "kernel_main");
    let arm_metadata = arm_main
        .find("frame_allocator::init_aarch64(&frame_pool.ranges, frame_metadata);")
        .ok_or(())?;
    if arm_metadata > arm_main.find("memory::init_aarch64_heap();").ok_or(())?
        || arm_metadata > arm_main.find("memory::kernel_stack::init();").ok_or(())?
        || arm_metadata > arm_main.find("kernel::process::init();").ok_or(())?
        || arm_main[..arm_metadata].contains("ProcessPageTable::new(")
    {
        return Err(());
    }
    Ok(())
}

fn validate_frame_ledger_init(sources: &[(String, String)]) -> Result<(), Vec<String>> {
    let mut failures = Vec::new();
    record(
        &mut failures,
        "frame-metadata build calls",
        validate_census(
            &census(sources, |source, mask| {
                code_offsets(source, mask, "frame_meta::build(")
            }),
            FRAME_METADATA_BUILD_CALLS,
        ),
    );
    record(
        &mut failures,
        "ProcessPageTable constructors",
        validate_census(
            &census(sources, |source, mask| {
                code_offsets(source, mask, "ProcessPageTable::new(")
            }),
            PROCESS_PAGE_TABLE_CONSTRUCTORS,
        ),
    );
    record_unit(
        &mut failures,
        "frame-ledger boot order",
        validate_frame_ledger_boot_order(sources),
    );
    failures.is_empty().then_some(()).ok_or(failures)
}

fn validate_frame_ledger_runtime_oracles(sources: &[(String, String)]) -> Result<(), ()> {
    let tests = source(sources, "kernel/src/memory/frame_allocator_tests.rs");
    let take_free = function_body(tests, "take_free_frame");
    let stale = function_body(tests, "stale_lease_fixture");
    let gate = function_body(tests, "frame_custody_refusal_gate_test");
    let healthy_guard = function_body(tests, "frame_custody_healthy_counters_test");
    let above_top = function_body(tests, "above_top_of_ram_frame");
    let never_allocated = function_body(tests, "reserve_never_allocated_frame");
    let allocator = source(sources, "kernel/src/memory/frame_allocator.rs");
    let returned = function_body(allocator, "return_lease");
    let counted = function_body(allocator, "counted");
    let claim = function_body(allocator, "count_refused_claim");
    let metadata = source(sources, "kernel/src/memory/frame_meta.rs");
    let retire = function_body(metadata, "retire");
    let begin = function_body(metadata, "free_begin");
    let entry = function_body(metadata, "entry");
    let registry = source(sources, "kernel/src/test_framework/registry.rs");
    let registry_mask = code_mask(registry);
    if !code_offsets(
        registry,
        &registry_mask,
        "use crate::memory::frame_allocator::frame_custody_refusal_gate_test as",
    )
    .is_empty()
    {
        return Err(());
    }
    let refusal_offsets =
        identifier_offsets(registry, &registry_mask, "frame_custody_refusal_gate_test");
    if refusal_offsets.len() != 1 {
        return Err(());
    }
    let refusal_def = enclosing_test_def(registry, &registry_mask, refusal_offsets[0]).ok_or(())?;
    if !code_offsets(
        registry,
        &registry_mask,
        "use crate::memory::frame_allocator::frame_custody_healthy_counters_test as",
    )
    .is_empty()
    {
        return Err(());
    }
    let healthy_offsets = identifier_offsets(
        registry,
        &registry_mask,
        "frame_custody_healthy_counters_test",
    );
    if healthy_offsets.len() != 1 {
        return Err(());
    }
    let healthy_def = enclosing_test_def(registry, &registry_mask, healthy_offsets[0]).ok_or(())?;
    let executor = source(sources, "kernel/src/test_framework/executor.rs");
    let run_all = function_body(executor, "run_all_tests");
    let run_staged = function_body(executor, "run_staged_tests");
    let serial = run_all
        .find("run_staged_tests(TestStage::SerialBoot)")
        .ok_or(())?;
    let parallel = run_all
        .find("run_staged_tests(TestStage::EarlyBoot)")
        .ok_or(())?;
    // #533 re-pin, per delta: the join-inline arm is now taken for the
    // SerialBoot stage on either architecture OR for every stage on an
    // architecture that dispatches subsystems one at a time. x86 became such an
    // architecture because the parallel cohort deadlocked the boot thread
    // against the Memory subsystem's kthread. The arm's body is unchanged and
    // is still pinned statement-for-statement below, as is the parallel arm's.
    let serial_condition = run_staged
        .find("if target_stage == TestStage::SerialBoot || dispatch_is_serialized() {")
        .ok_or(())?;
    let run_staged_mask = code_mask(run_staged);
    let serial_block = braced_block(run_staged, &run_staged_mask, serial_condition).ok_or(())?;
    if normalized_code(block_statements(serial_block).ok_or(())?)
        != "total_failed += join_test_thread(subsystem.id, handle);"
    {
        return Err(());
    }
    let mut else_cursor = serial_condition + serial_block.len();
    while else_cursor < run_staged.len()
        && (!run_staged_mask[else_cursor]
            || run_staged.as_bytes()[else_cursor].is_ascii_whitespace())
    {
        else_cursor += 1;
    }
    if !run_staged[else_cursor..].starts_with("else") {
        return Err(());
    }
    else_cursor += "else".len();
    while else_cursor < run_staged.len()
        && (!run_staged_mask[else_cursor]
            || run_staged.as_bytes()[else_cursor].is_ascii_whitespace())
    {
        else_cursor += 1;
    }
    if run_staged.as_bytes().get(else_cursor) != Some(&b'{') {
        return Err(());
    }
    let parallel_block = braced_block(run_staged, &run_staged_mask, else_cursor).ok_or(())?;
    if normalized_code(block_statements(parallel_block).ok_or(())?)
        != "handles.push((subsystem.id, handle));"
    {
        return Err(());
    }
    // Case D needs a published boot-CPU cache. The global free counts
    // require the gate to finish before the handoff to the SMP boot stage.
    let memory_init = function_body(source(sources, "kernel/src/memory/mod.rs"), "init");
    let main = source(sources, "kernel/src/main.rs");
    let boot = normalized_code(function_body(main, "kernel_main"));
    let gate_name = "run_x86_frame_custody_gate";
    let slots = boot.find("memory::kmem::init_cpu_slots(").ok_or(())?;
    let publish = boot.find("memory::kmem::register_cpu();").ok_or(())?;
    let injection = boot.find("memory::frame_allocator::run_x86_frame_custody_gate();").ok_or(())?;

    const DOUBLE_RETURN_ASSERTION: &str = "if return_lease(lease) != ReturnOutcome::Returned\n        || return_lease(lease) != ReturnOutcome::RefusedDoubleRelease\n        || free_list_len_for_gate() != free_before + 1\n        || !listed_free(lease.frame)\n        || !healthy_round_trip()\n    {";
    const STALE_FIXTURE_ASSERTION: &str =
        "if current.generation == stale.generation {";
    const STALE_RETURN_ASSERTION: &str = "if return_lease(stale) != ReturnOutcome::RefusedStale {";
    const GATE_PRECONDITION_ASSERTION: &str = "if start != [0; 5] {";
    const UNTRACKED_ASSERTION: &str =
        "if after_untracked[3] != before_untracked[3] + 1 || free_list_len_for_gate() != free_before {";
    const NEVER_ALLOCATED_ASSERTION: &str = "if counters()[2] != before_never[2] + 1
        || free_list_len_for_gate() != free_before
        || !healthy_round_trip()
    {";
    const DUPLICATE_CLEANUP: &str = "let still_listed = frames.iter().any(|&frame| frame_entry(frame).is_some_and(|entry| entry.flags() & PCP_CACHED != 0));\n    let live_after =";
    const DUPLICATE_OWNER_ASSERTION: &str = "if live_before.contains(&None)\n        || live_after != live_before\n        || !replacement_is_distinct\n        || counters()[4] != duplicate_before + 3\n    {";
    const AGGREGATE_ASSERTION: &str = "if end[0] != start[0] + 1\n        || end[1] != start[1] + 1\n        || end[2] != start[2] + 1\n        || end[3] != start[3] + 1\n        || end[4] != start[4] + 3\n    {";
    // The O2/B and O2/D guards. Pinned through their opening brace so an
    // always-false operand of ANY spelling — not just the nine the vacuity rule
    // knows — reds the suite (review-sweep-r4 finding 2).
    const STALE_OWNER_ASSERTION: &str =
        "if frame_state(current.frame) != Some((ST_ALLOCATED, current.generation)) {";
    const STALE_RECOVERY_ASSERTION: &str =
        "if return_lease(current) != ReturnOutcome::Returned || !healthy_round_trip() {";
    const DUPLICATE_FIXTURE_ASSERTION: &str = "let Some(replacement) = allocate_past_live_candidates(&frames) else {";
    const DUPLICATE_CLEANUP_ASSERTION: &str = "if !replacement_returned || !live_returned {";
    const DUPLICATE_RECOVERY_ASSERTION: &str = "if !healthy_round_trip() {";

    // E1-8: a fixture takes its frame out of the buddy, still free, and
    // the stale fixture claims it through the metadata.
    (take_free.contains("page_cache_cpu::drain_cpus(meta, &KernelZones, &KernelCaches, ")
        && take_free.trim_end().ends_with("z.buddy.take_frame(meta, pfn)).unwrap_or(false)\n}")
        && stale.contains("let generation = frame_meta()?.claim(pfn(stale.frame), 0, 0).ok()?;")
        && !take_free.contains("FrameLease {")
        && stale.contains("return_lease(stale)")
        && stale.contains("take_free_frame(stale.frame)")
        && stale.contains(STALE_FIXTURE_ASSERTION)
        && gate.contains(STALE_RETURN_ASSERTION)
        && gate.contains(GATE_PRECONDITION_ASSERTION)
        && gate.contains(UNTRACKED_ASSERTION)
        && gate.contains(NEVER_ALLOCATED_ASSERTION)
        && gate.contains(DOUBLE_RETURN_ASSERTION)
        && gate.contains(STALE_OWNER_ASSERTION)
        && gate.contains(STALE_RECOVERY_ASSERTION)
        && gate.contains(DUPLICATE_FIXTURE_ASSERTION)
        && gate.contains(DUPLICATE_CLEANUP_ASSERTION)
        && gate.contains(DUPLICATE_RECOVERY_ASSERTION)
        && gate.contains("above_top_of_ram_frame()")
        && gate.contains("deallocate_frame(untracked)")
        && gate.contains("reserve_never_allocated_frame()")
        && gate.contains("deallocate_frame(never_frame)")
        && never_allocated.contains("entry.state() == ST_NEVER")
        && never_allocated.contains("take_free_frame(frame).then_some(frame)")
        && !gate.contains("FrameLease {")
        && above_top.contains("MEMORY_INFO.get()")
        && above_top.contains("region.end")
        && above_top.contains(".max()")
        && returned.contains("meta.retire(frame, lease.generation)")
        && retire.contains("match self.free_begin(pfn, Some(generation)) {")
        && retire.contains("Ok(step) => self.free_finish(step),")
        && begin.contains("if observed >> 2 != generation {")
        && begin.contains("ST_FREE => return Err(ReturnOutcome::RefusedDoubleRelease),")
        && entry.contains("!= ST_UNTRACKED).then_some(meta)")
        && counted.contains(
            "ReturnOutcome::RefusedStale => teardown::FRAME_RETURN_REFUSED_STALE.increment()",
        )
        && counted.contains(
            "ReturnOutcome::RefusedDoubleRelease => teardown::FRAME_RETURN_REFUSED_DOUBLE.increment()",
        )
        && counted.contains(
            "teardown::FRAME_RETURN_REFUSED_NEVER_ALLOCATED.increment()",
        )
        && counted.contains(
            "ReturnOutcome::RefusedUntracked => teardown::FRAME_RETURN_REFUSED_UNTRACKED.increment()",
        )
        && !counted.contains("LostContended")
        && claim.contains("ClaimError::Allocated => teardown::FRAME_DUPLICATE_ALLOC_REFUSED.increment(),")
        && gate.contains(DUPLICATE_CLEANUP)
        && gate.contains(DUPLICATE_OWNER_ASSERTION)
        && gate.matches("healthy_round_trip()").count() == 4
        && gate.contains(AGGREGATE_ASSERTION)
        && refusal_def.contains("name: \"frame_custody_refusal_gate\"")
        && refusal_def.contains("arch: Arch::Aarch64")
        && refusal_def.contains("stage: TestStage::SerialBoot")
        && healthy_def.contains("name: \"frame_custody_healthy_counters\"")
        && healthy_def.contains("arch: Arch::Aarch64")
        && healthy_def.contains("stage: TestStage::ProcessContext")
        && healthy_guard.contains("if counters() != [1, 1, 1, 1, 3] {")
        && healthy_guard.contains("TestResult::Fail(")
        && serial < parallel
        && function_body(registry, "test_timer_init").contains("test_timer_ticks()")
        && direct_call_offsets(memory_init, gate_name).is_empty()
        && direct_call_offsets(main, gate_name).len() == 1
        && slots < publish && publish < injection
        && direct_call_offsets(&boot, "start_application_processors").is_empty())
        .then_some(())
        .ok_or(())
}

/// Always-true / always-false operands in the boot-test oracle surface.
/// HT-2's prefix-pin class was closed instance-by-instance twice; this closes the
/// spelling itself, so a new assertion cannot be neutered without a red suite.
fn validate_no_vacuous_test_conditions(sources: &[(String, String)]) -> Result<(), ()> {
    const PATHS: [&str; 4] = [
        "kernel/src/memory/frame_allocator_tests.rs",
        "kernel/src/test_framework/registry.rs",
        "kernel/src/test_framework/executor.rs",
        "kernel/src/tracing/providers/teardown.rs",
    ];
    const SHAPES: [&str; 9] = [
        "&& false",
        "false &&",
        "|| true",
        "true ||",
        "if false",
        "if true",
        "while false",
        "#[cfg(never)]",
        "#[cfg(any())]",
    ];

    for path in PATHS {
        let normalized = normalized_code(source(sources, path));
        for shape in SHAPES {
            if normalized.contains(shape) {
                eprintln!("vacuous boot-test condition in {path}: {shape}");
                return Err(());
            }
        }
    }
    Ok(())
}

/// The x86 harness's *pass mechanism*, not just its shape. The five `contains`
/// checks below prove the gate looks for the right markers; the block above them
/// proves the recorded verdict is actually spent — `set -e` still on, `$passed`
/// asserted explicitly (so a false verdict ends the run), and no early or zero
/// exit able to pre-empt it (review-sweep-r4 finding 4). The PCI census now runs
/// before that assertion on purpose, so a boot which hangs in enumeration gets
/// the census-specific failure rather than aborting first on the aggregate
/// verdict. Its no-match assignment is allowed to continue only through the
/// explicit `|| true`, then `test -n "$PCI_CENSUS_LINE"` spends the result before
/// the verdict and the marker-count assertions.
///
/// The verdict assertion is `test "$passed" = true`, not a bare `$passed`: a
/// bare boolean variable executed as a command is silent on failure under
/// `set -e` (bash prints nothing of its own), so a genuine FAIL died with no
/// verdict text and no serial pointer — the diagnosis channel for every x86
/// gate red. The ERR trap installed near the top of the script
/// (`report_gate_failure`) is what makes that failure loud: it fires on every
/// uncaught nonzero exit under `set -e` (including this assertion and the ~40
/// marker-count `test` assertions below it), prints an explicit FAIL line,
/// tails the run's serial output, and then performs the one exit this harness
/// needs after a verdict has already been computed and found false:
/// `exit "$exit_code"`. That is not a shortcut that pre-empts the verdict — it
/// re-raises the same nonzero status the silent abort already carried, with
/// the diagnosis attached — so it is allowed alongside the plain `exit 1`
/// sites below.
fn validate_x86_frame_custody_harness(script: &str) -> Result<(), ()> {
    const FRAME_VECTOR: &str = "FRAME_CUSTODY_PATTERN='\\[FRAME_CUSTODY_COUNTERS:x86:double=1:stale=1:never=1:untracked=1:duplicate=3\\]'";
    const PT_CUSTODY_VECTOR: &str = "PT_CUSTODY_LITERAL='[PT_CUSTODY_COUNTERS:x86:recorded=14:no_proof=0:no_arch=0:terminated=1:undecided=1:retired=2:returned=14:lost=0:requeued=0]'";
    const PT_COHORT_VECTOR: &str = "PT_COHORT_LITERAL='[PT_RETIRE_COHORT:x86:children=64:retired=65:returned=837:recorded=772:lost=0:no_arch=0:undecided=0:mid_retire=0:kstack_returns=64:balance=0]'";
    const PT_EXEC_COHORT_VECTOR: &str = "PT_EXEC_COHORT_LITERAL='[PT_EXEC_COHORT:x86:children=16:superseded=3:roots=64:returned=832:recorded=768:lost=0:leaf_recorded=256:leaf_released=256:leaf_returned=192:custody_refused=0:decref_unregistered=0:undecided=0:mid_retire=0:no_arch=0:balance=0]' # The returned and recorded table-frame fields are pinned from the measured run plus 3 clock-page tables per root (#3652).";
    const EXEC_DETACH_ORACLE_VECTOR: &str = "EXEC_DETACH_ORACLE_LITERAL='[EXEC_DETACH_ORACLE:x86:bodies=2:fail_preserved=2:group_waited=2:took_over=2:fresh_root=2:sharer_kept=2:custody_balance=0:leaf_residual=0:stack_residual=0:kstack_frames_released=128:old_group_reached_pre=2:group_reached_post=2:member_id_unused_post=2]'";
    const CLONE_ADMISSION_ORACLE_VECTOR: &str = "CLONE_ADMISSION_ORACLE_LITERAL='[CLONE_ADMISSION_ORACLE:x86:admitted=1:refused=2:creating_refused=1:published_admitted=2:balance=0]'";
    const EXEC_FAILED_RELEASE_ORACLE_VECTOR: &str = "EXEC_FAILED_RELEASE_ORACLE_PATTERN='\\[EXEC_FAILED_RELEASE_ORACLE:x86:used_before=[0-9]+:used_after=[0-9]+:recorded_pre=3:leaf_recorded=1:leaf_released=1:leaf_returned=1:tables_returned=4:roots_retired=1:undecided=0:live_refused=0\\]'";
    const EXEC_FAILED_RELEASE_PROD_VECTOR: &str = "EXEC_FAILED_RELEASE_PROD_LITERAL='[EXEC_FAILED_RELEASE_PROD:x86:plain_err=true:plain_kept=true:argv_err=true:argv_kept=true:name_kept=true:balance=0:undecided=0:mid_retire=0:lost=0:custody_refused=0:decref_unregistered=0:double=0:stale=0:untracked=0:root_slot_refused=0]'";
    const BXTEST_DISK_REBUILD: &str =
        "rm -f target/test_binaries.img\ncargo run -p xtask -- create-test-disk";
    const EXT2_DISK_REBUILD: &str =
        "rm -f target/ext2.img\n./scripts/create_ext2_disk.sh";
    if script.contains("test -f target/ext2.img")
        || !script.contains(BXTEST_DISK_REBUILD)
        || !script.contains(EXT2_DISK_REBUILD)
    {
        return Err(());
    }
    let exact_marker_count = |marker: &str| {
        let needle = format!("grep -h -c '\\[TEST:process:{marker}:PASS\\]'");
        script.find(&needle).is_some_and(|start| {
            let tail = &script[start..];
            let end = tail.find("\n    test ").unwrap_or(tail.len());
            tail[..end].contains(")\" -eq 1")
        })
    };
    let mut bare_verdict = false;
    let mut passed_false_assignments = 0usize;
    let mut passed_true_assignments = 0usize;
    let mut passed_reads = 0usize;
    for line in script.lines() {
        let statement = line.trim();
        if statement == "passed=false" {
            passed_false_assignments += 1;
        }
        if statement == "passed=true" {
            passed_true_assignments += 1;
        }
        if !statement.starts_with('#') {
            passed_reads += statement.matches("$passed").count();
        }
        if statement == "test \"$passed\" = true" {
            bare_verdict = true;
        }
        if statement.split_whitespace().next() == Some("exit")
            && statement != "exit 1"
            && statement != "exit \"$exit_code\""
        {
            eprintln!("x86 harness gained an exit that pre-empts its verdict: {statement}");
            return Err(());
        }
    }
    let verdict_false = script.find("passed=false").ok_or(())?;
    let verdict_true = script.find("passed=true").ok_or(())?;
    let verdict_spent = script.find("\n    test \"$passed\" = true\n").ok_or(())?;
    let census_assignment = script
        .find("\n    PCI_CENSUS_LINE=$(grep -h -E '")
        .ok_or(())?;
    let census_presence = script
        .find("\n    test -n \"$PCI_CENSUS_LINE\"\n")
        .ok_or(())?;
    let counter_check = script
        .find("\n    test \"$(grep -h -c '\\[TEST:process:frame_custody_refusal_gate:PASS\\]'")
        .ok_or(())?;
    let census_assignment_is_explicitly_tolerated =
        script[census_assignment..census_presence].contains("| tail -1) || true");

    (bare_verdict
        && script.contains("trap 'report_gate_failure \"$LINENO\" \"$BASH_COMMAND\"' ERR")
        && script.contains("set -euo pipefail")
        && !script.contains("set +")
        && passed_false_assignments == 1
        && passed_true_assignments == 1
        && passed_reads == 1
        && verdict_false < verdict_true
        && verdict_true < census_assignment
        && census_assignment < census_presence
        && census_assignment_is_explicitly_tolerated
        && census_presence < verdict_spent
        && verdict_spent < counter_check
        && !script.contains("grep -q '\\[BOOT_TESTS:PASS\\]'")
        && !script.contains("grep -q 'KERNEL_POST_TESTS_COMPLETE'")
        && script.contains("advance_stage_marker_only")
        && script.contains("[TESTS_COMPLETE:0/0]")
        && script.contains(FRAME_VECTOR)
        && script.contains(PT_CUSTODY_VECTOR)
        && script.contains(PT_COHORT_VECTOR)
        && script.contains(PT_EXEC_COHORT_VECTOR)
        && script.contains(EXEC_DETACH_ORACLE_VECTOR)
        && script.contains(CLONE_ADMISSION_ORACLE_VECTOR)
        && script.contains(EXEC_FAILED_RELEASE_ORACLE_VECTOR)
        && script.contains(EXEC_FAILED_RELEASE_PROD_VECTOR)
        && script.matches("frame_custody_refusal_gate:PASS").count() == 2
        && script.matches("page_table_custody_disposition_gate:PASS").count() == 2
        && script.matches("x86_retire_cohort:PASS").count() == 2
        && script.matches("x86_exec_cohort:PASS").count() == 2
        && script.matches("exec_detach_oracle:PASS").count() == 2
        && script.matches("clone_admission_oracle:PASS").count() == 2
        && exact_marker_count("frame_custody_refusal_gate")
        && exact_marker_count("page_table_custody_disposition_gate")
        && exact_marker_count("x86_retire_cohort")
        && exact_marker_count("x86_exec_cohort")
        && exact_marker_count("exec_detach_oracle")
        && exact_marker_count("clone_admission_oracle")
        && script.contains("grep -qE \"$FRAME_CUSTODY_PATTERN\"")
        && script.contains("grep -qF \"$PT_CUSTODY_LITERAL\"")
        && script.contains("grep -qF \"$PT_COHORT_LITERAL\"")
        && script.contains("grep -qF \"$PT_EXEC_COHORT_LITERAL\"")
        && script.contains("grep -qF \"$EXEC_DETACH_ORACLE_LITERAL\"")
        && script.contains("grep -qF \"$CLONE_ADMISSION_ORACLE_LITERAL\"")
        && script.contains("grep -qE \"$EXEC_FAILED_RELEASE_ORACLE_PATTERN\"")
        && script.contains("grep -qF \"$EXEC_FAILED_RELEASE_PROD_LITERAL\"")
        && script.contains("grep -h -E -c \"$FRAME_CUSTODY_PATTERN\"")
        && script.contains("grep -h -F -c \"$PT_CUSTODY_LITERAL\"")
        && script.contains("grep -h -F -c \"$PT_COHORT_LITERAL\"")
        && script.contains("grep -h -F -c \"$PT_EXEC_COHORT_LITERAL\"")
        && script.contains("grep -h -F -c \"$EXEC_DETACH_ORACLE_LITERAL\"")
        && script.contains("grep -h -F -c \"$CLONE_ADMISSION_ORACLE_LITERAL\"")
        && script.contains("grep -h -E -c \"$EXEC_FAILED_RELEASE_ORACLE_PATTERN\"")
        && script.contains("grep -h -F -c \"$EXEC_FAILED_RELEASE_PROD_LITERAL\"")
        && script.contains("-eq 1")
        && script.contains("x86 frame-custody gate run")
        && script.matches("BOOT_TESTS:FAIL|KERNEL PANIC|panic!").count() == 2)
    .then_some(())
    .ok_or(())
}

/// The PostScheduler workqueue probe must wait on the workqueue's own completion
/// handshake and score a counter that advances only when the scheduled closure
/// ran. The #519/#521 campaign's progress-bounded-wait norm forbids the spin
/// budget this replaced, and TRAP-LIST HT-3 requires the fall-through verdict to
/// be pinned so reverting it to `TestResult::Pass` cannot pass the suite.
fn validate_workqueue_progress_wait(registry: &str) -> Result<(), ()> {
    let body = function_body(registry, "test_workqueue_operational");
    for forbidden in [
        "for _ in 0..",
        "spin_loop",
        "get_monotonic_time",
        "rdtsc",
        "elapsed",
    ] {
        if body.contains(forbidden) {
            eprintln!("workqueue probe regained a timing-based wait: {forbidden}");
            return Err(());
        }
    }
    let wait = body.find("work.wait();").ok_or(())?;
    let completion = body.find("if !work.is_completed() {").ok_or(())?;

    (body.contains("static WORK_RUNS: AtomicU32 = AtomicU32::new(0);")
        && body.contains("let before = WORK_RUNS.load(Ordering::SeqCst);")
        && body.contains("WORK_RUNS.fetch_add(1, Ordering::SeqCst);")
        && body.contains("if !workqueue::schedule_work(Arc::clone(&work)) {")
        && body.contains("TestResult::Fail(\"workqueue refused the scheduled work\")")
        && body.contains("TestResult::Fail(\"workqueue wait returned before the work completed\")")
        && body.contains("if WORK_RUNS.load(Ordering::SeqCst) != before.wrapping_add(1) {")
        && body.contains(
            "TestResult::Fail(\"workqueue did not execute scheduled work exactly once\")",
        )
        && wait < completion)
        .then_some(())
        .ok_or(())
}

fn validate_frame_ledger_counter_inventory(provider: &str) -> Result<(), ()> {
    const EXPECTED: [&str; 6] = [
        "FRAME_RETURN_REFUSED_DOUBLE",
        "FRAME_RETURN_REFUSED_STALE",
        "FRAME_RETURN_REFUSED_NEVER_ALLOCATED",
        "FRAME_RETURN_REFUSED_UNTRACKED",
        "FRAME_DUPLICATE_ALLOC_REFUSED",
        "FRAME_RETURN_REFUSED_LIVE_LEAF",
    ];
    let expected: BTreeSet<_> = EXPECTED.into_iter().map(str::to_owned).collect();
    let declared: BTreeSet<_> = provider
        .split("counter!(")
        .skip(1)
        .filter_map(|rest| {
            rest.trim_start()
                .split_once(',')
                .map(|(name, _)| name.trim())
        })
        .filter(|name| {
            name.starts_with("FRAME_RETURN_REFUSED_")
                || *name == "FRAME_DUPLICATE_ALLOC_REFUSED"
                || *name == "FRAME_LOST_CONTENDED"
        })
        .map(str::to_owned)
        .collect();
    let inventory = provider
        .split("pub static COUNTERS")
        .nth(1)
        .ok_or(())?
        .split("];")
        .next()
        .ok_or(())?;

    // P6a PR-2 re-pin, derived per delta: 83 + TOMBSTONE_RESIDENT (the gauge)
    // + TOMBSTONE_REMOVED (the removal counter) + RECLAIM_ABANDONED_UNQUEUED
    // (binding condition C2 path (c), which requires `abandon_unqueued_reclaim`
    // to gain a counter in this PR) = 86. The two TOMBSTONE_JOIN counters were
    // already declared in PR-1 and are not part of this delta.
    // #653 adds RECLAIM_PASS_SELECTION_CAPPED, the production drain's
    // selection-cap counter, for 87. G35 adds PT_RECLAIM_NONEMPTY, for 88.
    // E1-3 removes FRAME_LOST_CONTENDED with LostContended, for 87.
    // DEV-320 adds the four EXIT_RETIRE_* counters of exit-time retirement, for 91.
    (declared == expected
        && EXPECTED
            .iter()
            .all(|counter| inventory.contains(&format!("&{counter},")))
        && provider.contains("pub const COUNTER_COUNT: usize = 91;"))
    .then_some(())
    .ok_or(())
}

fn validate_process_table_recorder(
    sources: &[(String, String)],
) -> Result<(), Vec<String>> {
    let mut failures = Vec::new();
    let mut recorder_sites = census(sources, |source, mask| {
        code_offsets(source, mask, "TableRecorder(tables)")
    });
    recorder_sites.retain(|(path, _), _| path == "kernel/src/memory/process_memory.rs");
    record(
        &mut failures,
        "process mapper recorder sites",
        validate_census(&recorder_sites, TABLE_RECORDER_SITES),
    );

    let process_memory = source(sources, "kernel/src/memory/process_memory.rs");
    let mask = code_mask(process_memory);
    for forbidden in [
        "GlobalFrameAllocator",
        "pub fn mapper(",
        "pub fn allocate_stack(",
        "fn deep_copy_pml4_entry",
        "fn deep_copy_l3_entry",
        "fn deep_copy_l2_entry",
    ] {
        if !code_offsets(process_memory, &mask, forbidden).is_empty() {
            eprintln!("R2 process mapper escape hatch restored: {forbidden}");
            failures.push(format!("R2 process mapper escape hatch restored: {forbidden}"));
        }
    }

    let recorder = function_body(process_memory, "allocate_frame");
    record_unit(
        &mut failures,
        "TableRecorder allocation flow changed",
        (recorder.contains("let lease = allocate_frame_leased()?")
            && recorder.contains("self.0.record(lease);")
            && recorder.contains("Some(frame)")
            && !recorder.contains("deallocate_frame")
            && !recorder.contains("return_lease"))
        .then_some(())
        .ok_or(()),
    );
    failures.is_empty().then_some(()).ok_or(failures)
}

fn validate_process_page_table_drop_is_non_freeing(sources: &[(String, String)]) -> Result<(), ()> {
    let process_memory = source(sources, "kernel/src/memory/process_memory.rs");
    let process_drop = process_memory
        .find("impl Drop for ProcessPageTable")
        .ok_or(())?;
    let drop_body = function_body(&process_memory[process_drop..], "drop");
    (drop_body.contains("Disposition::Undecided")
        && drop_body.contains("trace_count!")
        && drop_body.contains("PT_ROOT_DROPPED_UNDECIDED")
        && ["deallocate_frame", "return_lease", "retire_bounded"]
            .iter()
            .all(|forbidden| !drop_body.contains(forbidden)))
    .then_some(())
    .ok_or(())
}

fn validate_process_page_table_dispositions(
    sources: &[(String, String)],
) -> Result<(), Vec<String>> {
    let mut failures = Vec::new();
    let adapted_paths = [
        "kernel/src/task/process_task.rs",
        "kernel/src/process/manager.rs",
    ];
    let mut abandon_sites = census_tagged(sources, |source, mask| {
        let bytes = source.as_bytes();
        let reason_prefix = "AbandonReason::";
        let reason_offsets = code_offsets(source, mask, reason_prefix);
        let mut sites: Vec<_> = method_call_offsets(source, mask, "abandon")
            .into_iter()
            .flat_map(|call| {
                let Some(open) = next_code(source, mask, call + "abandon".len()) else {
                    return Vec::new();
                };
                let Some(close) = matching_paren(source, mask, open) else {
                    return Vec::new();
                };
                reason_offsets
                    .iter()
                    .copied()
                    .filter(|offset| open < *offset && *offset < close)
                    .filter_map(|offset| {
                        let start = next_code(source, mask, offset + reason_prefix.len())?;
                        let mut end = start;
                        while end < bytes.len() && mask[end] && identifier_byte(bytes[end]) {
                            end += 1;
                        }
                        (end > start).then(|| {
                            (
                                call,
                                format!("{reason_prefix}{}", &source[start..end]),
                            )
                        })
                    })
                    .collect()
            })
            .collect();

        // The reservation-failure fallback chooses its reason under cfg and
        // passes the local through the one consuming call. Treat both cfg arms
        // as disposition producers and pin the call through its semicolon.
        if code_offsets(source, mask, "fn abandon_unqueued_reclaim").len() == 1 {
            let body = function_body(source, "abandon_unqueued_reclaim");
            let normalized = normalized_code(body);
            if normalized.contains("page_table.abandon(reason);") {
                let base = body.as_ptr() as usize - source.as_ptr() as usize;
                let body_mask = code_mask(body);
                for reason in ["NoProofPipeline", "NoArchPipeline"] {
                    let needle = format!("AbandonReason::{reason}");
                    sites.extend(code_offsets(body, &body_mask, &needle).into_iter().map(
                        |offset| (base + offset, needle.clone()),
                    ));
                }
            }
        }
        sites
    });
    abandon_sites.retain(|(path, _), _| adapted_paths.contains(&path.as_str()));
    record(
        &mut failures,
        "process page-table abandon sites",
        validate_census(&abandon_sites, PROCESS_PAGE_TABLE_ABANDON_SITES),
    );

    for path in adapted_paths {
        let module = source(sources, path);
        if !call_sites_with_argument(module, "drop", "page_table.take()").is_empty() {
            eprintln!("R5 raw page-table drop restored in {path}");
            failures.push(format!("R5 raw page-table drop restored in {path}"));
        }
    }

    let process_memory = source(sources, "kernel/src/memory/process_memory.rs");
    let bodies = module_function_bodies(process_memory);
    if let Some(cleanup_bodies) = bodies.get("cleanup_for_exec") {
        let custody_shaped = cleanup_bodies.iter().filter(|body| {
            (body.contains("self.release_mapped_leaves();")
                || body.contains("if self.release_mapped_leaves_bounded(budget) != RetireProgress::Complete {\n            return RetireProgress::Budgeted;\n        }"))
                && body.contains("self.retire_bounded(pid, budget)")
                && !body.contains("Disposition::")
                && !body.contains("deallocate_frame")
                && !body.contains("Vec::new")
                && !body.contains("log::")
                && !body.contains("PhysFrame::containing_address")
        });
        if cleanup_bodies.len() != 1 || custody_shaped.count() != 1 {
            failures.push("cleanup_for_exec is no longer a single custody-shaped body".to_owned());
        }
    } else {
        failures.push("cleanup_for_exec disposition bodies disappeared".to_owned());
    }
    failures.is_empty().then_some(()).ok_or(failures)
}

fn validate_process_page_table_retire_site(
    sources: &[(String, String)],
) -> Result<(), Vec<String>> {
    let mut failures = Vec::new();
    let process_task = source(sources, "kernel/src/task/process_task.rs");
    let retire_sites = census(sources, |source, mask| {
        call_offsets(source, mask, "retire_bounded")
    });
    record(
        &mut failures,
        "retire_bounded callers",
        validate_census(&retire_sites, PROCESS_PAGE_TABLE_RETIRE_SITES),
    );

    let mut reclaim_sites = census(sources, |source, mask| {
        call_offsets(source, mask, "reclaim_bounded")
    });
    reclaim_sites.retain(|(path, _), _| path == "kernel/src/task/process_task.rs");
    record(
        &mut failures,
        "reclaim_bounded callers",
        validate_census(&reclaim_sites, PENDING_RECLAIM_BOUNDED_SITES),
    );

    let reclaim_present = process_task.contains("fn reclaim_bounded(&mut self)") || process_task.contains("fn reclaim_bounded(&mut self, frame_budget: u32)");
    let drain_present = process_task.contains("fn reclaim_deferred_process_resources_for_pass(");
    if !reclaim_present {
        failures.push("missing fn reclaim_bounded (with or without a frame budget)".to_owned());
    }
    if !drain_present {
        failures.push("missing fn reclaim_deferred_process_resources_for_pass".to_owned());
    }
    if reclaim_present && drain_present {
        let reclaim = function_body(process_task, "reclaim_bounded");
        let drain = function_body(process_task, "reclaim_deferred_process_resources_for_pass");
        let structural = (|| -> Result<(), ()> {
            (reclaim.matches(".retire_bounded(").count() == 1
                && drain.matches(".reclaim_bounded(").count() == 1
                && drain
                    .find("if let Some(blocker) = proof.blocker()")
                    .ok_or(())?
                    < drain.find(".reclaim_bounded(").ok_or(())?
                && drain.find(".reclaim_bounded(").ok_or(())?
                    < drain.find("record_reclaim(reclaim.pid)").ok_or(())?)
            .then_some(())
            .ok_or(())
        })();
        record_unit(
            &mut failures,
            "proof-gated reclaim ordering changed",
            structural,
        );
    }
    let probe = function_body(process_task, "reclaim_progress_gate_test");
    record_unit(
        &mut failures,
        "boot-test reclaim caller lost its proof gates",
        (probe.contains("let proof = production.lock_free_root_proof(&snapshot, true);")
            && probe.contains("let peers_clear = production.release_root_on_peers();")
            && probe.contains("let clear = proof.blocker().is_none() && peers_clear\n            && !production.cached_root_is_live() && !production.live_row_names_root();")
            && probe.contains("let progress = if clear {\n            Some(production.reclaim_bounded(PRODUCTION_RECLAIM_FRAME_BUDGET))"))
        .then_some(())
        .ok_or(()),
    );
    failures.is_empty().then_some(()).ok_or(failures)
}

fn validate_process_page_table_counter_inventory(sources: &[(String, String)]) -> Result<(), ()> {
    const EXPECTED: [&str; 13] = [
        "PT_TABLE_FRAMES_RECORDED",
        "PT_ROOT_ABANDONED_NO_PROOF",
        "PT_ROOT_ABANDONED_NO_ARCH",
        "PT_ROOT_ABANDONED_TERMINATED",
        "PT_ROOT_DROPPED_UNDECIDED",
        "PT_ROOTS_RETIRED",
        "PT_TABLE_FRAMES_RETURNED",
        "PT_RETIRE_FRAMES_LOST",
        "PT_ROOT_DROPPED_MID_RETIRE",
        "PT_RETIRE_BUDGET_REQUEUED",
        "PT_ROOT_SLOT_REFUSED",
        "PT_SHADOW_ROOT_CLEARED",
        "PT_RECLAIM_NONEMPTY",
    ];
    let provider = source(sources, "kernel/src/tracing/providers/teardown.rs");
    let expected: BTreeSet<_> = EXPECTED.into_iter().map(str::to_owned).collect();
    let declared: BTreeSet<_> = provider
        .split("counter!(")
        .skip(1)
        .filter_map(|rest| {
            rest.trim_start()
                .split_once(',')
                .map(|(name, _)| name.trim())
        })
        .filter(|name| name.starts_with("PT_"))
        .map(str::to_owned)
        .collect();
    let inventory = provider
        .split("pub static COUNTERS")
        .nth(1)
        .ok_or(())?
        .split("];")
        .next()
        .ok_or(())?;
    // P6a PR-2 re-pin, derived per delta: 83 + TOMBSTONE_RESIDENT (the gauge)
    // + TOMBSTONE_REMOVED (the removal counter) + RECLAIM_ABANDONED_UNQUEUED
    // (binding condition C2 path (c), which requires `abandon_unqueued_reclaim`
    // to gain a counter in this PR) = 86. The two TOMBSTONE_JOIN counters were
    // already declared in PR-1 and are not part of this delta.
    // #653 adds RECLAIM_PASS_SELECTION_CAPPED, the production drain's
    // selection-cap counter, for 87. G35 adds PT_RECLAIM_NONEMPTY, for 88.
    // E1-3 removes FRAME_LOST_CONTENDED with LostContended, for 87.
    // DEV-320 adds the four EXIT_RETIRE_* counters of exit-time retirement, for 91.
    if declared != expected
        || !EXPECTED
            .iter()
            .all(|counter| inventory.contains(&format!("&{counter},")))
        || !provider.contains("pub const COUNTER_COUNT: usize = 91;")
    {
        return Err(());
    }
    for counter in EXPECTED {
        let declaration = provider.find(counter).ok_or(())?;
        if provider[declaration.saturating_sub(80)..declaration].contains("#[cfg(") {
            return Err(());
        }
    }

    let process_memory = source(sources, "kernel/src/memory/process_memory.rs");
    let record = function_body(process_memory, "record");
    let abandon = function_body(process_memory, "abandon");
    let process_drop = process_memory
        .find("impl Drop for ProcessPageTable")
        .ok_or(())?;
    let drop_body = function_body(&process_memory[process_drop..], "drop");
    if !process_memory.contains("pub(crate) fn retire_bounded") {
        return Err(());
    }
    let retire = function_body(process_memory, "retire_bounded");
    let map_page = function_body(process_memory, "map_page_as");
    let task = source(sources, "kernel/src/task/process_task.rs");
    let cleanup_bodies = module_function_bodies(process_memory)
        .remove("cleanup_for_exec")
        .ok_or(())?;
    (record.contains("PT_TABLE_FRAMES_RECORDED")
        && abandon.contains("PT_ROOT_ABANDONED_NO_PROOF")
        && abandon.contains("PT_ROOT_ABANDONED_NO_ARCH")
        && abandon.contains("PT_ROOT_ABANDONED_TERMINATED")
        && drop_body.contains("PT_ROOT_DROPPED_UNDECIDED")
        && drop_body.contains("PT_ROOT_DROPPED_MID_RETIRE")
        && retire.contains("record_pt_frame_returned")
        // E1-3: a returned frame is linked, not dropped, so retirement has no lost arm.
        && !retire.contains("record_pt_frame_lost")
        && !retire.contains("LostContended")
        && retire.contains("record_pt_root_retired")
        && task.contains("PT_RETIRE_BUDGET_REQUEUED")
        && map_page.contains("PT_ROOT_SLOT_REFUSED")
        && cleanup_bodies.len() == 1
        && cleanup_bodies
            .iter()
            .filter(|body| {
                (body.contains("self.release_mapped_leaves();")
                    || body.contains("if self.release_mapped_leaves_bounded(budget) != RetireProgress::Complete {\n            return RetireProgress::Budgeted;\n        }"))
                    && body.contains("self.retire_bounded(pid, budget)")
            })
            .count()
            == 1)
    .then_some(())
    .ok_or(())
}

fn validate_root_slot_custody(sources: &[(String, String)]) -> Result<(), ()> {
    let process_memory = source(sources, "kernel/src/memory/process_memory.rs");
    if !process_memory.contains("enum RootSlotCustody")
        || !process_memory.contains("struct RootSlotOwnership")
        || !process_memory.contains("owned_root_slots: RootSlotOwnership,")
    {
        return Err(());
    }
    let custody = function_body(process_memory, "root_slot_custody");
    if !custody.contains("self.root_slot_populated(page_addr)")
        || !custody.contains("self.owned_root_slots.contains(slot)")
        || !custody.contains("RootSlotCustody::Vacant")
        || !custody.contains("RootSlotCustody::Owned")
        || !custody.contains("RootSlotCustody::Inherited")
    {
        return Err(());
    }
    let map = function_body(process_memory, "map_page_as");
    let refusal = map
        .find("root_custody == RootSlotCustody::Inherited")
        .ok_or(())?;
    let counter = map.find("PT_ROOT_SLOT_REFUSED").ok_or(())?;
    let refused = map
        .find("return Err(\"Cannot map into an inherited root page-table slot\");")
        .ok_or(())?;
    let reserve = map.find(".try_reserve_page(page_addr)").ok_or(())?;
    let publish = map.find("mapper.map_to_with_table_flags(").ok_or(())?;
    let claim = map.find("self.owned_root_slots.insert(").ok_or(())?;
    if !(refusal < counter
        && counter < refused
        && refused < reserve
        && reserve < publish
        && publish < claim)
    {
        return Err(());
    }
    let flags = function_body(process_memory, "update_page_flags");
    let flags_refusal = flags.find("RootSlotCustody::Inherited").ok_or(())?;
    if !flags.contains("PT_ROOT_SLOT_REFUSED") || flags_refusal > flags.find(".unmap(").ok_or(())? {
        return Err(());
    }
    // x86's PML4[0], map_page's claim, and table_prepare's install, which
    // links a table only into an empty root entry (E1-12).
    let mask = code_mask(process_memory);
    if code_offsets(process_memory, &mask, "owned_root_slots.insert(").len() != 3 {
        return Err(());
    }
    let install = function_body(process_memory, "install");
    if !install.contains("self.table.owned_root_slots.insert(index)") {
        return Err(());
    }
    let cost = function_body(process_memory, "gate_sentinel_cost");
    let sentinels = function_body(process_memory, "gate_sentinels");
    if !cost.contains("RootSlotCustody::Inherited")
        || !sentinels.contains("(sentinels.len() == count).then_some(sentinels)")
    {
        return Err(());
    }
    Ok(())
}

fn validate_process_page_table_exit_paths_are_minimal(
    sources: &[(String, String)],
) -> Result<(), ()> {
    let process_memory = source(sources, "kernel/src/memory/process_memory.rs");
    if !process_memory.contains("pub(crate) fn retire_bounded") {
        return Err(());
    }
    let task = source(sources, "kernel/src/task/process_task.rs");
    if !(task.contains("fn reclaim_bounded(&mut self)") || task.contains("fn reclaim_bounded(&mut self, frame_budget: u32)")) {
        return Err(());
    }
    let process_drop = process_memory
        .find("impl Drop for ProcessPageTable")
        .ok_or(())?;
    let unpublished_drop = process_memory
        .find("impl Drop for UnpublishedPageTable")
        .ok_or(())?;
    for body in [
        function_body(process_memory, "abandon"),
        function_body(&process_memory[process_drop..], "drop"),
        function_body(&process_memory[unpublished_drop..], "drop"),
        function_body(process_memory, "release_leaf_record"),
        function_body(process_memory, "release_mapped_leaves"),
        function_body(process_memory, "release_mapped_leaves_bounded"),
        function_body(process_memory, "retire_bounded"),
        function_body(task, "reclaim_bounded"),
    ] {
        for forbidden in [
            "log::",
            "serial_println!",
            "format!",
            "vec!",
            "Vec::",
            "alloc::",
            "reserve(",
            "try_reserve(",
        ] {
            if body.contains(forbidden) {
                eprintln!("R7 page-table exit path gained {forbidden}");
                return Err(());
            }
        }
    }
    Ok(())
}

fn validate_leaf_custody(sources: &[(String, String)]) -> Result<(), ()> {
    let process_memory = source(sources, "kernel/src/memory/process_memory.rs");
    let allocator = source(sources, "kernel/src/memory/frame_allocator.rs");
    let metadata = source(sources, "kernel/src/memory/frame_metadata.rs");
    let fork = source(sources, "kernel/src/process/fork.rs");
    let interrupts = source(sources, "kernel/src/interrupts.rs");
    let arm_exception = source(sources, "kernel/src/arch_impl/aarch64/exception.rs");
    let stack = source(sources, "kernel/src/memory/stack.rs");
    let manager = source(sources, "kernel/src/process/manager.rs");
    let arm_elf = source(sources, "kernel/src/arch_impl/aarch64/elf.rs");

    let map = function_body(process_memory, "map_page_as");
    let reserve = map.find(".try_reserve_page(page_addr)").ok_or(())?;
    // The reservation makes every level of the page's record path, each by a
    // fallible allocation, so the insert after the frame reference cannot fail.
    //
    // DEV-315: below the root each level is `LeafNode::child`, which makes
    // its slot by the same `leaf_slot` and marks it in the node's occupancy.
    let reserve_page = function_body(process_memory, "try_reserve_page");
    let slot = function_body(process_memory, "leaf_slot");
    let child = function_body(process_memory, "child");
    if !reserve_page.contains("leaf_slot(&mut self.root)?.child(root)?.child(gig)?.child(span)?;")
        || !child.contains("let child = leaf_slot(&mut slots[index])?;")
        || !child.contains("occupied.set(index);")
        || !slot.contains("Box::<T>::try_new_zeroed().map_err(")
        || !slot.contains("slot.insert(node)")
    {
        return Err(());
    }
    let acquire = map.find("acquire_leaf_mapping(frame)").ok_or(())?;
    let insert = map.find("self.leaves.insert(LeafRecord {").ok_or(())?;
    let publish = map.find("mapper.map_to_with_table_flags(").ok_or(())?;
    let committed = map.find("LEAF_MAPPINGS_RECORDED").ok_or(())?;
    if !(reserve < acquire && acquire < insert && insert < publish && publish < committed)
        || !map.contains("self.leaves.remove(page_addr);")
        || !map.contains("frame_decref(frame)")
    {
        return Err(());
    }

    let unmap = function_body(process_memory, "unmap_page");
    let unmap_deferred = function_body(process_memory, "unmap_page_deferred");
    let released_leaf = process_memory
        .find("impl ReleasedLeaf")
        .ok_or(())?;
    let flush_leaf = function_body(&process_memory[released_leaf..], "flush");
    let flushed_leaf = process_memory
        .find("impl FlushedLeaf")
        .ok_or(())?;
    let release_leaf = function_body(&process_memory[flushed_leaf..], "release");
    let release = function_body(process_memory, "release_leaf_record");
    let drain = function_body(process_memory, "release_mapped_leaves");
    // Ordinary reclaim and exec cleanup release leaves through the bounded
    // walker, so it carries the same custody contract as the full drain: a
    // record found by page authorizes a 4 KiB release, anything else is a
    // counted refusal, and completion clears the records exactly once.
    let bounded_drain = function_body(process_memory, "release_mapped_leaves_bounded");
    if !process_memory.contains("struct LeafRecord")
        || !process_memory.contains("page: u64")
        || !process_memory.contains("fn search(&self, page: u64) -> Option<LeafRecord>")
        || !unmap.contains("self.unmap_page_deferred(page)?")
        || !unmap.contains("Self::release_leaf_record(leaf.record, leaf.frame);")
        || !unmap_deferred.contains("self.leaves.search(page_addr)")
        || !unmap_deferred.contains("Ok(ReleasedLeaf {\n            record,\n            frame,\n            root: self.level_4_frame.start_address().as_u64(),\n        })")
        || !flush_leaf.contains("tlb::flush_user_page(self.root, VirtAddr::new(self.record.page));")
        || !release_leaf.contains("ProcessPageTable::release_leaf_record(self.record, self.frame)")
        || !release.contains("frame_decref(frame)")
        || !release.contains("deallocate_leaf_frame(frame) == ReturnOutcome::Returned")
        || !drain.contains("self.walk_mapped_pages(")
        || !drain.contains("match leaves.search(page) {")
        || !drain.contains("self.leaves.clear();")
        || !drain.contains("self.leaves.released = true;")
        || !bounded_drain.contains("if self.leaves.released {\n            return RetireProgress::Complete;\n        }")
        || !bounded_drain.contains("match self.leaves.search(address) {")
        || !bounded_drain.contains("Some(record) if shift == 12 => Self::release_leaf_record(")
        || !bounded_drain.contains("LEAF_CUSTODY_REFUSED")
        || bounded_drain.matches("Self::release_leaf_record(").count() != 1
        || bounded_drain.contains("frame_decref(")
        || bounded_drain.contains("deallocate_leaf_frame(")
        || !bounded_drain.contains("self.leaves.clear_bounded(budget)")
        || !bounded_drain.contains("self.leaves.released = true;")
    {
        return Err(());
    }

    let decref = function_body(allocator, "decref_leaf_mapping");
    let frame_meta = source(sources, "kernel/src/memory/frame_meta.rs");
    let meta_decref = function_body(frame_meta, "decref_leaf");
    let retire = function_body(frame_meta, "retire");
    let begin = function_body(frame_meta, "free_begin");
    let finish = function_body(frame_meta, "free_finish");
    if !meta_decref.contains("if refs == 0 {\n                return Decref::Refused;")
        || !decref.contains("Decref::Refused => {")
        || !decref.contains("LEAF_DECREF_UNREGISTERED")
        || !decref.contains("Decref::Remaining | Decref::External => false,")
        || decref.matches("true").count() != 1
        || !retire.contains("Ok(step) => self.free_finish(step),")
        || !begin.contains("if meta.leaf_refs.load(Ordering::Acquire) != 0 {\n                return Err(ReturnOutcome::RefusedLiveLeaf);")
        || !finish.contains("if meta.leaf_refs.load(Ordering::SeqCst) == 0 {\n                return ReturnOutcome::Returned;")
        || !finish.contains("if meta.leaf_refs.load(Ordering::SeqCst) != 0 {\n                return ReturnOutcome::RefusedLiveLeaf;")
        || !metadata.contains("decref_leaf_mapping(frame)")
    {
        return Err(());
    }

    for converted in [fork, interrupts, arm_exception] {
        let mask = code_mask(converted);
        if !code_offsets(converted, &mask, "frame_register(").is_empty()
            || !code_offsets(converted, &mask, "frame_incref(").is_empty()
        {
            return Err(());
        }
    }
    // B42/B43 delete the v1 window/compositor external-span registrar.
    // x86-64 fbmmap uses the ordinary map_page custody checked above.
    if stack.matches("register_external_leaf_frame(frame)?;").count() != 2 {
        return Err(());
    }

    let unpublished = process_memory
        .find("impl Drop for UnpublishedPageTable")
        .ok_or(())?;
    let unpublished_drop = function_body(&process_memory[unpublished..], "drop");
    if unpublished_drop.find("page_table.release_mapped_leaves();").ok_or(())?
        > unpublished_drop
            .find("page_table.retire_bounded(self.pid, &mut budget)")
            .ok_or(())?
        || !arm_elf.contains("deallocate_leaf_frame(new_frame)")
    {
        return Err(());
    }
    let exec_bodies = module_function_bodies(manager);
    let mut execs = Vec::new();
    for name in ["exec_process", "exec_process_with_argv"] {
        for body in exec_bodies.get(name).into_iter().flatten() {
            execs.push(*body);
        }
    }
    let arm_exec_count = execs.iter().filter(|body| body.contains("[ARM64]")).count();
    let x86_exec_count = execs
        .iter()
        .filter(|body| !body.contains("[ARM64]"))
        .count();
    // Pin the census and both reset shapes: a fifth exec body, or any body that
    // silently drops either half of the detach, must fail this ratchet.
    if execs.len() != 4 || arm_exec_count != 2 || x86_exec_count != 2 {
        return Err(());
    }
    let preparations = exec_bodies.get("prepare_exec_image").ok_or(())?;
    if preparations.len() != 2 { return Err(()); }
    for publisher in execs {
        let body = if publisher.contains("prepared.take()") {
            let preparation = preparations.iter().find(|body|
                body.contains("[ARM64]") == publisher.contains("[ARM64]")
            ).ok_or(())?;
            if !preparation.contains("Ok(PreparedExecImage {")
                || preparation.contains(".address_space") {
                return Err(());
            }
            format!("{preparation}\n{publisher}")
        } else { publisher.to_string() };
        let carrier = if publisher.contains("prepared.take()") {
            "UnpublishedPageTable::from_box("
        } else { "UnpublishedPageTable::new(" };
        // E2.8: the new table is published into the new address space, and
        // the row then swaps to that space, leaving (and retiring, when it was
        // the last row) the old one. The swap supersedes the old root and
        // detaches the row from any space it shared; exec joins no space.
        let guard = body.find(carrier).ok_or(())?;
        let load = body.find("load_elf_into_page_table(").ok_or(())?;
        let publish = body.find("new_page_table.publish()").ok_or(())?;
        let swap = ".address_space\n            .replace(new_space.clone())";
        let supersede = body.find(swap).ok_or(())?;
        if !(guard < load && load < publish && publish < supersede)
            || body.matches(carrier).count() != 1
            || body.matches("new_page_table.publish()").count() != 1
            || body.matches(swap).count() != 1
            || body.contains(".address_space.take()")
            || body.contains("add_row(") {
            return Err(());
        }
        let thread_group_reset = body.find("process.thread_group_id = None;").ok_or(())?;
        if thread_group_reset < publish
            || body.matches("process.thread_group_id = None;").count() != 1
            || body.contains("process.thread_group_id = Some(")
        {
            return Err(());
        }
    }

    // Census the writer shapes across production modules, not a known-name list:
    // exec may clear the pair, but it must never become another group-join site.
    let production_group_sources = [
        source(sources, "kernel/src/syscall/clone.rs"),
        manager,
        source(sources, "kernel/src/process/process.rs"),
    ];
    if production_group_sources
        .iter()
        .map(|body| group_join_writes(body, &code_mask(body)).len())
        .sum::<usize>()
        != 1
        || production_group_sources
            .iter()
            // The one address-space join: clone(CLONE_VM)'s `add_row` (E2.8).
            .map(|body| body.matches(".add_row()").count())
            .sum::<usize>()
            != 1
    {
        return Err(());
    }

    let gate = function_body(process_memory, "page_table_custody_disposition_gate_test");
    for required in [
        "corrupt_executable_fixture()",
        "Err(\"Segment data out of bounds\")",
        "drop(unpublished);",
        "used_after != used_before",
        "let clock_leaves = crate::time::user_clock::leaves_per_table();",
        "let tables = 4 + crate::time::user_clock::tables_beside(CORRUPT_EXECUTABLE_FIRST_PAGE);",
        "!= leaf_recorded_before + 1 + clock_leaves",
        "!= leaf_released_before + 1 + clock_leaves",
        "LEAF_FRAMES_RETURNED.aggregate() != leaf_returned_before + 1",
        "PT_TABLE_FRAMES_RETURNED.aggregate() != tables_returned_before + tables",
        "crate::time::user_clock::mapped_for_gate() != clock_mapped_before + clock_leaves",
        "nodes_made != nodes_made_before + tables || nodes_freed != nodes_freed_before + tables",
        "PT_ROOTS_RETIRED.aggregate() != roots_retired_before + 1",
        "[EXEC_FAILED_RELEASE_ORACLE:aarch64:",
        "x86_corrupt_executable_fixture()",
        "[EXEC_FAILED_RELEASE_ORACLE:x86:",
    ] {
        if !gate.contains(required) {
            return Err(());
        }
    }

    for body in [release, drain, bounded_drain, decref, function_body(allocator, "deallocate_leaf_frame")] {
        for forbidden in [
            "log::",
            "serial_println!",
            "format!",
            "vec!",
            "Vec::",
            "alloc::",
            "reserve(",
            "try_reserve(",
        ] {
            if body.contains(forbidden) {
                return Err(());
            }
        }
    }
    Ok(())
}

/// Each architecture has one per-thread cached-root writer, and the cached
/// leg of the retirement proof reads both: aarch64's setter, used by both
/// cache and clear, and x86_64's `Thread::set_dispatch_root`, the root a user
/// thread is dispatched on, set by the dispatch's first lookup and by exec
/// (#1635). Discover assignments structurally, then require every writer to
/// belong to one of those two setters.
fn validate_cached_ttbr0_single_writer(sources: &[(String, String)]) -> Result<(), ()> {
    const ALLOWED: [(&str, &str); 2] = [
        ("kernel/src/arch_impl/aarch64/context_switch.rs", "set_thread_cached_ttbr0"),
        ("kernel/src/task/thread.rs", "set_dispatch_root"),
    ];
    let mut writers = Vec::new();
    for (path, module) in sources {
        let mask = code_mask(module);
        writers.extend(
            assignment_offsets(module, &mask, "cached_ttbr0")
                .into_iter()
                .map(|offset| (path.as_str(), offset)),
        );
    }
    if writers.len() != ALLOWED.len() {
        return Err(());
    }
    for (path, setter) in ALLOWED {
        let module = source(sources, path);
        let span = function_span(module, setter);
        if writers
            .iter()
            .filter(|(writer_path, offset)| *writer_path == path && span.contains(offset))
            .count()
            != 1
        {
            return Err(());
        }
    }
    Ok(())
}

/// The shared proof must dispatch to both architectures' real hardware and
/// shadow readers without taking the scheduler or process-manager lock in its
/// lock-free phase.
fn validate_root_proof_architecture_legs(sources: &[(String, String)]) -> Result<(), ()> {
    let process = source(sources, "kernel/src/task/process_task.rs");
    let shared = function_body(process, "lock_free_root_proof");
    if !shared.contains("self.any_root_matches(local_hardware_root())")
        || !shared.contains("shadow_root_is_live(self, self.after_epoch.online_mask)")
        || shared.contains("with_scheduler")
        || shared.contains("process::manager")
    {
        return Err(());
    }

    let bodies = module_function_bodies(process);
    let hardware = bodies.get("local_hardware_root").ok_or(())?;
    let shadow = bodies.get("shadow_root_is_live").ok_or(())?;
    let clear_shadow = bodies.get("clear_shadow_root").ok_or(())?;
    if hardware.len() != 2 || shadow.len() != 2 || clear_shadow.len() != 1 {
        return Err(());
    }
    let clear_shadow = clear_shadow[0];
    let defer = function_body(process, "defer_process_resources");
    if clear_shadow
        .matches("crate::per_cpu::get_saved_process_cr3()")
        .count()
        != 1
        || clear_shadow
            .matches("crate::per_cpu::set_saved_process_cr3(0)")
            .count()
            != 1
        || defer.matches("clear_shadow_root(").count() != 1
    {
        return Err(());
    }
    let arm_hardware = hardware
        .iter()
        .find(|body| body.contains("local_ttbr0_root()"))
        .ok_or(())?;
    let x86_hardware = hardware
        .iter()
        .find(|body| body.contains("x86_64::registers::control::Cr3::read()"))
        .ok_or(())?;
    let arm_shadow = shadow
        .iter()
        .find(|body| body.contains("is_ttbr0_root_live_in_mask("))
        .ok_or(())?;
    let x86_shadow = shadow
        .iter()
        .find(|body| body.contains("get_next_cr3()"))
        .ok_or(())?;
    if !x86_hardware.contains(".start_address()")
        || !x86_hardware.contains(".as_u64()")
        || !arm_shadow.contains("page_table.level_4_frame().start_address().as_u64()")
        || !x86_shadow.contains("online_mask & (1 << cpu) != 0")
        || !x86_shadow.contains("get_saved_process_cr3()")
    {
        return Err(());
    }

    let spans = rendered_item_spans(&item_spans(process, &code_mask(process)));
    for (body, needle, expected_path) in [
        (*arm_hardware, "local_ttbr0_root()", "#[cfg(target_arch=aarch64)] fn local_hardware_root"),
        (*x86_hardware, "x86_64::registers::control::Cr3::read()", "#[cfg(target_arch=x86_64)] fn local_hardware_root"),
        (*arm_shadow, "is_ttbr0_root_live_in_mask(", "#[cfg(target_arch=aarch64)] fn shadow_root_is_live"),
        (*x86_shadow, "get_saved_process_cr3()", "#[cfg(target_arch=x86_64)] fn shadow_root_is_live"),
    ] {
        let offsets = code_offsets(body, &code_mask(body), needle);
        let base = body.as_ptr() as usize - process.as_ptr() as usize;
        if offsets.len() != 1 || item_path_at(&spans, base + offsets[0]) != expected_path {
            return Err(());
        }
    }
    Ok(())
}

/// claim-lint:ok: 3 of 3 x86 production call sites are enumerated in the census
/// this comment introduces.
/// Exact drain membership. All three x86 production calls (sys_spawn,
/// sys_execv_with_frame, and sys_fork_with_parent_context as of #745) are
/// normal-context sites; the interrupt-return function is explicitly
/// excluded. The one boot-test caller is the #653 refusal injection, which
/// must stay a single call.
fn validate_deferred_reclaim_drain_sites(
    sources: &[(String, String)],
) -> Result<(), Vec<String>> {
    let mut failures = Vec::new();
    record(
        &mut failures,
        "deferred-reclaim drain callers",
        validate_census(
            &census(sources, |module, mask| {
                call_offsets(module, mask, "reclaim_deferred_process_resources")
            }),
            DEFERRED_RECLAIM_DRAIN_SITES,
        ),
    );

    let context_switch = source(sources, "kernel/src/interrupts/context_switch.rs");
    let interrupt_return = function_body(context_switch, "check_need_resched_and_switch");
    let idle = function_body(context_switch, "idle_loop");
    let interrupt_return_mask = code_mask(interrupt_return);
    if ["reclaim_deferred_process_resources", "reclaim_while_idle"].iter().any(|name| {
        !call_offsets(interrupt_return, &interrupt_return_mask, name).is_empty()
    }) || call_offsets(idle, &code_mask(idle), "reclaim_while_idle").len() != 1
    {
        failures.push("x86 drain entered interrupt-return context or left idle_loop".to_owned());
    }

    let process_mod = source(sources, "kernel/src/process/mod.rs");
    let exit = function_body(process_mod, "exit_process_and_retire");
    let exit_mask = code_mask(exit);
    let calls = call_offsets(exit, &exit_mask, "reclaim_deferred_process_resources");
    if calls.len() != 1 {
        failures.push("x86 post-exit drain site changed".to_owned());
    } else {
        let cfg = code_offsets(exit, &exit_mask, "#[cfg")
            .into_iter()
            .filter(|offset| *offset < calls[0])
            .next_back();
        let cfg_is_x86 = cfg.and_then(|offset| {
            let open = exit[offset..].find('[').map(|relative| offset + relative)?;
            let close = matching_bracket(exit.as_bytes(), &exit_mask, open)?;
            Some(&exit[offset..=close])
        });
        if !cfg_is_x86.is_some_and(|attribute| {
            attribute.contains("target_arch") && attribute.contains("\"x86_64\"")
        }) {
            failures.push("post-exit drain lost its x86-only statement cfg".to_owned());
        }
    }
    failures.is_empty().then_some(()).ok_or(failures)
}

/// The interrupt-return hook accounts user time, then stamps one epoch before scheduling.
fn validate_x86_epoch_stamp_is_minimal(sources: &[(String, String)]) -> Result<(), ()> {
    let context_switch = source(sources, "kernel/src/interrupts/context_switch.rs");
    let body = function_body(context_switch, "check_need_resched_and_switch");
    let mask = code_mask(body);
    let stamps = call_offsets(body, &mask, "note_scheduling_epoch");
    if stamps.len() != 1 {
        return Err(());
    }
    let prefix = &body[..stamps[0]];
    let thread = source(sources, "kernel/src/task/thread.rs");
    let guard = item_body_for_path(context_switch, "impl Drop for ReturnUserTime::fn drop").ok_or(())?;
    let mut accounting = vec![prefix, guard];
    for name in ["enter_kernel_time", "resume_user_time", "switch_timer_mode", "update_timer_cpu", "current_cpu_thread"] {
        accounting.push(function_body(thread, name));
    }
    for body in accounting {
        let mask = code_mask(body);
        if ["log::", "serial_println!", "format!", "Vec::", "alloc::"]
            .iter()
            .any(|forbidden| !code_offsets(body, &mask, forbidden).is_empty())
            || !call_offsets(body, &mask, "lock").is_empty()
        {
            return Err(());
        }
    }
    let statements = block_statements(body).ok_or(())?;
    if !normalized_code(statements)
        .starts_with("if (interrupt_frame.code_segment.0 & 3) == 3 { crate::task::thread::enter_kernel_time(); } let _user_time = ReturnUserTime(interrupt_frame as *const InterruptStackFrame); crate::task::scheduler::note_scheduling_epoch(crate::per_cpu::cpu_id());")
    {
        return Err(());
    }
    Ok(())
}

fn validate_pr1c_retirement_oracles(sources: &[(String, String)]) -> Result<(), ()> {
    let provider = source(sources, "kernel/src/tracing/providers/teardown.rs");
    let gate = function_body(provider, "fork_exit_defer_reclaim_pairing_test");
    let sentinels = function_body(provider, "map_retire_sentinels");
    for required in [
        "map_retire_sentinels(child_page_table.as_mut())",
        "let allocator_used_before = frame_allocator_used_frames();",
        // DEV-242(3a): the leak verdict reads the window's own frame tally.
        "let window = match crate::memory::frame_tally::OracleWindow::open() {",
        "let window = window.close();",
        "if !window.kept_nothing() || window.reading.taken.iter().sum::<u64>() < table_frames_returned_delta + leaf_frames_returned_delta {",
        "retire leak oracle: the cohort kept a frame it claimed",
        "let pending_old_pid = pairing_child_pids[0];",
        "let pending_old_roots = u64::from(has_pending_old_root);",
        "if counts.roots_retired != 1 + pending_old_roots {",
        "if counts.table_frames_recorded != expected_tables + pending_old_tables {",
        "if counts.table_frames_returned != counts.table_frames_recorded + counts.roots_retired {",
        "counts.table_frames_lost != 0",
        "retire cohort per-PID anti-vacuity table count was not exact",
        "retire cohort per-PID committed return equality failed",
        "refusal_counters_after != refusal_counters_before",
        "PT_ROOT_ABANDONED_NO_ARCH",
        "saturating_sub(no_arch_before)",
        "[PT_RETIRE_ORACLE:aarch64:cycles=64:",
        "[PT_LEAF_ORACLE:aarch64:cycles=64:",
        "let expected_leaves = (RETIRE_SENTINEL_SUBTREES * pairing_child_pids.len()) as u64;",
        "if clock_leaves != tables_made * crate::time::user_clock::leaves_per_table()",
        "leaf_mappings_recorded_delta != expected_leaves + clock_leaves",
        "leaf_mappings_released_delta != expected_leaves + clock_leaves",
        "leaf_frames_returned_delta != expected_leaves",
        "leaf leak oracle committed-effect accounting was not exact",
        "let fork_result = manager.fork_process_with_page_table(",
        "let cohort_recorded = expected_tables * pairing_child_pids.len() as u64",
        "+ expected_pending_old_tables;",
        "let allocator_balance = allocator_used_after as i64 - allocator_used_before as i64;",
        "|| no_arch_delta != 0",
        "[TEST:process:x86_retire_cohort:PASS]",
        "[PT_RETIRE_COHORT:x86:children={}:retired={}:returned={}:recorded={}:lost={}:no_arch={}:undecided={}:mid_retire={}:kstack_returns={}:balance={}]",
        ":kstack_returns={}",
        "if kstack_returns != pairing_child_pids.len() as u64 {",
        "pairing sentinel hierarchy cost changed between children",
    ] {
        if !gate.split_whitespace().collect::<Vec<_>>().join(" ").contains(required) {
            return Err(());
        }
    }
    if !sentinels.contains(".gate_sentinels(RETIRE_SENTINEL_SUBTREES)")
        || !sentinels.contains("page_table.gate_page_is_unmapped(page)")
        || !sentinels.contains("expected += sentinel.table_frames as u64;")
        || gate.contains("let expected_tables = 9")
        // The global used count moves with heap growth and other threads, so
        // it is printed, not the verdict (DEV-242(3a)).
        || gate.contains("if allocator_used_after != allocator_used_before")
    {
        return Err(());
    }
    Ok(())
}

/// DEV-242(3a): the frame-count oracles (F4, the 64-cycle retire oracle,
/// exec_detach and init_designation) judge the frames their own thread claims
/// in the window, through `frame_tally`, and the tally sees the 4 claim and
/// 2 return paths of the frame allocator. Heap growth since #3302 and other test
/// threads' frames move the global used count those oracles compared before.
fn validate_frame_tally_oracles(sources: &[(String, String)]) -> Result<(), String> {
    let find = |path: &str| {
        sources
            .iter()
            .find(|(candidate, _)| candidate == path)
            .map(|(_, text)| text.as_str())
            .ok_or(format!("missing {path}"))
    };
    let allocator = find("kernel/src/memory/frame_allocator.rs")?;
    let tally = find("kernel/src/memory/frame_tally.rs")?;
    let process_memory = find("kernel/src/memory/process_memory.rs")?;
    let provider = find("kernel/src/tracing/providers/teardown.rs")?;
    // Whitespace collapsed and whole-line comments dropped, string literals
    // kept (the failure messages are pinned).
    let collapsed = |text: &str| {
        text.lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .flat_map(str::split_whitespace)
            .collect::<Vec<_>>()
            .join(" ")
    };
    let has_fn = |text: &str, name: &str| text.contains(&format!("fn {name}("));
    for name in ["tally_claim", "tally_return", "tally_site", "tally_armed", "allocated_site"] {
        if !has_fn(allocator, name) {
            return Err(format!("frame_allocator.rs lost {name}"));
        }
    }

    // The 4 claim paths tell the tally; the 2 return paths tell it before the
    // frame can reach a free list and be claimed again. Read without comments,
    // so a commented-out call does not count.
    for (function, call) in [
        ("allocate_claimed", "tally_claim(found, site, owner);"),
        ("allocate_frames_ahead", "tally_claim(pfn, site, 0);"),
        ("allocate_run", "tally_claim(base + index, site, owner);"),
        ("alloc_pages", "if tally_armed() { for frame in pfn..pfn + (1 << order) { tally_claim(frame, site, 0); } }"),
    ] {
        if normalized_code(function_body(allocator, function)).matches(call).count() != 1 {
            return Err(format!("{function} does not tell the frame tally its claim"));
        }
    }
    let returned = normalized_code(function_body(allocator, "return_lease"));
    let site = returned.find("let site = tally_site(meta, frame);");
    let retire = returned.find("meta.retire(frame, lease.generation)");
    let guard = returned.find("if outcome == ReturnOutcome::Returned {");
    let note = returned.find("let wait = frame_ctx() != Ctx::Atomic; tally_return(frame, site);");
    let free = returned.find("page_cache_cpu::free(meta, ");
    match (site, retire, guard, note, free) {
        (Some(site), Some(retire), Some(guard), Some(note), Some(free))
            if site < retire && retire < guard && guard < note && note < free => {}
        _ => return Err("return_lease does not tell the tally before the free list".to_owned()),
    }
    let block = normalized_code(function_body(allocator, "return_block"));
    let note = "if tally_armed() { for frame in pfn..pfn + (1 << order) { tally_return(frame, site); } }";
    match (block.find(note), block.find("z.free(meta, pfn, order)")) {
        (Some(note), Some(free)) if note < free => {}
        _ => return Err("return_block does not tell the tally before the free list".to_owned()),
    }

    // Only the heap's 3 layers are outside a tally. The VA windows' own pages
    // count in their own class, bounded by the windows' settled structure
    // growth. Only the owner thread's claims, outside interrupts, read with
    // interrupts masked, count.
    let code = collapsed(tally);
    for required in [
        "const HEAP_FILES: [&str; 3] = [\"memory/kmem.rs\", \"memory/heap.rs\", \"memory/large.rs\"];",
        "const KVA_FILE: &str = \"memory/kva.rs\";",
        "Some(file) if HEAP_FILES.contains(&file) => None, Some(KVA_FILE) => Some(KVA_STRUCTURE), _ => Some(class),",
    ] {
        if !code.contains(required) {
            return Err(format!("the tally's site classes changed: {required}"));
        }
    }
    let key = normalized_code(function_body(tally, "current_key"));
    if !key.starts_with("fn current_key() -> (usize, bool) { crate::arch_without_interrupts(|| {") {
        return Err("the tally reads the thread key with interrupts enabled".to_owned());
    }
    let claim = normalized_code(function_body(tally, "note_claim"));
    if !claim.contains("IN_FLIGHT.fetch_add(1, Ordering::SeqCst); let owner = OWNER.load(Ordering::SeqCst);")
        || !claim.contains("if owner > BUSY && current_key() == (owner, false) {")
        || !claim.contains("if let Some(class) = tally_class(file, class) { SET.insert(pfn, class); }")
    {
        return Err("the tally's claim filter changed".to_owned());
    }
    let ret = normalized_code(function_body(tally, "note_return"));
    if !ret.contains("IN_FLIGHT.fetch_add(1, Ordering::SeqCst); let owner = OWNER.load(Ordering::SeqCst);")
        || !ret.contains("if owner > BUSY && SET.remove(pfn).is_none() && current_key() == (owner, false) {")
        || !ret.contains("SET.note_foreign(class);")
    {
        return Err("the tally no longer takes a returned frame out of its set".to_owned());
    }
    let arm = normalized_code(function_body(tally, "arm"));
    if !arm.contains("OWNER .compare_exchange(0, BUSY, Ordering::SeqCst, Ordering::SeqCst)")
        || !arm.contains("while IN_FLIGHT.load(Ordering::SeqCst) != 0 {")
    {
        return Err("the tally's arming handshake is no longer SeqCst".to_owned());
    }
    let kept = normalized_code(function_body(tally, "kept"));
    let nothing = normalized_code(function_body(tally, "kept_nothing"));
    let foreign = normalized_code(function_body(tally, "foreign_beyond_stacks"));
    if !kept.contains("let released = self.reading.structure_released; let unreturned = released.saturating_sub(self.reading.returned[KVA_STRUCTURE]); self.reading.live() - structure + unreturned")
        || !nothing.contains("self.kept() == 0 && !self.reading.overflowed")
        || !foreign.contains("self.reading.foreign.iter().sum::<u64>() - self.reading.foreign[KERNEL_STACKS]")
    {
        return Err("the tally's kept or foreign verdict changed".to_owned());
    }
    // A window structure page the window gives up (`TableFrames::free`) is
    // noted to the tally before it is returned, so a dropped return is kept
    // with no install to excuse it. The bound is the window's own releases,
    // not a global table count another CPU's maps move.
    let kva = find("kernel/src/memory/kva.rs")?;
    let release = normalized_code(function_body(kva, "free"));
    match (
        release.find("super::frame_tally::note_structure_release(page / 4096);"),
        release.find("free_frame(page);"),
    ) {
        (Some(note), Some(free)) if note < free => {}
        _ => return Err("TableFrames::free does not note its release to the tally".to_owned()),
    }
    if tally.contains("table_stamp") {
        return Err("the tally bounds window structure by a global table count again".to_owned());
    }

    // F4 (ARM64): no kept frame, no foreign return, and anti-vacuity against
    // the custody counters' frames.
    let f4 = collapsed(function_body(process_memory, "page_table_custody_disposition_gate_test"));
    let arm64 = f4
        .split("#[cfg(target_arch = \"x86_64\")]")
        .next()
        .unwrap_or_default();
    for required in [
        "let window = match crate::memory::frame_tally::OracleWindow::open() {",
        "drop(unpublished); let window = window.close();",
        "if !window.kept_nothing() || window.reading.foreign.iter().sum::<u64>() != 0 || window.reading.taken.iter().sum::<u64>() < custody_frames {",
        "F4: failed exec kept a frame it claimed",
    ] {
        if !arm64.contains(required) {
            return Err(format!("F4 lost {required}"));
        }
    }
    if arm64.contains("if used_after != used_before") {
        return Err("F4's ARM64 verdict compares the global used count again".to_owned());
    }

    // The retire cohort: no foreign return beyond kernel stacks, and since
    // 403f55016 no ARM64 exit walks leaves under PM.
    let retire = collapsed(function_body(provider, "fork_exit_defer_reclaim_pairing_test"));
    for required in [
        "if window.foreign_beyond_stacks() != 0 { return TestResult::Fail( \"retire leak oracle: the cohort returned a frame it did not claim\", );",
        "#[cfg(target_arch = \"aarch64\")] if TEARDOWN_MASKED_FRAMES_WALKED .aggregate() .saturating_sub(masked_frames_walked_before) != 0 || FD_CLOSES_UNDER_PM .aggregate() .saturating_sub(fd_closes_under_pm_before) == 0 { return TestResult::Fail(\"ARM64 deferred exits walked leaves or lost the FD workload\");",
    ] {
        if !retire.contains(required) {
            return Err(format!("the retire cohort lost {required}"));
        }
    }

    // exec_detach: both residuals are the window's own frames.
    let detach = collapsed(function_body(provider, "exec_detach_oracle_test"));
    for required in [
        "let window = match crate::memory::frame_tally::OracleWindow::open() {",
        "let window = window.close();",
        "let stack_residual = window.kept() as i64;",
        "let kstack_frames_released = window.reading.returned[crate::memory::frame_tally::KERNEL_STACKS];",
        "if window.reading.overflowed && first_failure.is_none() { first_failure = Some(\"exec detach frame tally overflowed\"); }",
        "if window.foreign_beyond_stacks() != 0 && first_failure.is_none() { first_failure = Some(\"exec detach returned a frame it did not claim\"); }",
        "if stack_residual != EXPECTED_STACK_RESIDUAL && first_failure.is_none() {",
        "if EXPECTED_STACK_RESIDUAL_PRE_KSTACK_RELEASE - stack_residual != kstack_frames_released as i64",
    ] {
        if !detach.contains(required) {
            return Err(format!("exec_detach lost {required}"));
        }
    }
    if detach.contains("frame_allocator_used_frames()") || detach.contains("kernel_stack_pool_counters()") {
        return Err("exec_detach reads a global frame count again".to_owned());
    }

    // init_designation: both windows are tallies.
    let init = collapsed(function_body(provider, "init_designation_oracle_test"));
    for required in [
        "let construct_window = match crate::memory::frame_tally::OracleWindow::open() {",
        "let construct_residual = construct_window.kept() as i64;",
        "let designation_window = match crate::memory::frame_tally::OracleWindow::open() {",
        "let designation_balance = designation_window.kept() as i64;",
        "if (construct_window.reading.overflowed || designation_window.reading.overflowed) && first_failure.is_none() { first_failure = Some(\"init designation frame tally overflowed\"); }",
        "if (construct_window.foreign_beyond_stacks() != 0 || designation_window.foreign_beyond_stacks() != 0) && first_failure.is_none() { first_failure = Some(\"init designation returned a frame it did not claim\"); }",
        "if construct_residual != 0 && first_failure.is_none() {",
        "if designation_balance != 0 && first_failure.is_none() {",
    ] {
        if !init.contains(required) {
            return Err(format!("init_designation lost {required}"));
        }
    }
    if init.contains("frame_allocator_used_frames()") {
        return Err("init_designation reads the global used count again".to_owned());
    }
    Ok(())
}

#[test]
fn frame_count_oracles_judge_their_own_frames() {
    let sources = rust_sources_below("kernel/src");
    validate_frame_tally_oracles(sources).unwrap_or_else(|reason| panic!("{reason}"));

    // Each weakening below turns the validator red.
    for (path, needle, replacement) in [
        ("kernel/src/memory/frame_allocator.rs", "tally_claim(found, site, owner);", ""),
        ("kernel/src/memory/frame_allocator.rs", "tally_claim(pfn, site, 0);", "// tally_claim(pfn, site, 0);"),
        ("kernel/src/memory/frame_allocator.rs", "tally_claim(frame, site, 0);", ""),
        (
            "kernel/src/memory/frame_allocator.rs",
            "Ctx::Atomic;\n        tally_return(frame, site);",
            "Ctx::Atomic;\n        if pfn(lease.frame) % 2 == 0 {\n            tally_return(frame, site);\n        }",
        ),
        ("kernel/src/memory/frame_tally.rs", "\"memory/large.rs\"];", "\"memory/large.rs\", \"memory/kernel_stack.rs\"];"),
        ("kernel/src/memory/frame_tally.rs", "Some(KVA_FILE) => Some(KVA_STRUCTURE),", "Some(KVA_FILE) => None,"),
        ("kernel/src/memory/frame_tally.rs", "current_key() == (owner, false) {\n        let (file, class)", "current_key().0 == owner {\n        let (file, class)"),
        ("kernel/src/memory/frame_tally.rs", "OWNER\n            .compare_exchange(0, BUSY, Ordering::SeqCst, Ordering::SeqCst)", "OWNER\n            .compare_exchange(0, BUSY, Ordering::AcqRel, Ordering::Acquire)"),
        ("kernel/src/memory/frame_tally.rs", "self.kept() == 0 && !self.reading.overflowed", "!self.reading.overflowed"),
        (
            "kernel/src/memory/frame_tally.rs",
            "self.reading.live() - structure + unreturned",
            "self.reading.live() - structure",
        ),
        (
            "kernel/src/memory/kva.rs",
            "super::frame_tally::note_structure_release(page / 4096);",
            "let _ = page;",
        ),
        ("kernel/src/memory/process_memory.rs", "|| window.reading.foreign.iter().sum::<u64>() != 0", ""),
        (
            "kernel/src/tracing/providers/teardown.rs",
            "if window.foreign_beyond_stacks() != 0 {",
            "if window.foreign_beyond_stacks() != 0 && false {",
        ),
        (
            "kernel/src/tracing/providers/teardown.rs",
            "        .saturating_sub(masked_frames_walked_before)\n        != 0\n        || FD_CLOSES_UNDER_PM",
            "        .saturating_sub(masked_frames_walked_before)\n        == 0\n        || FD_CLOSES_UNDER_PM",
        ),
        (
            "kernel/src/tracing/providers/teardown.rs",
            "let stack_residual = window.kept() as i64;",
            "let stack_residual = frame_allocator_used_frames() as i64;",
        ),
        (
            "kernel/src/tracing/providers/teardown.rs",
            "let designation_balance = designation_window.kept() as i64;",
            "let designation_balance = 0i64;",
        ),
        (
            "kernel/src/tracing/providers/teardown.rs",
            "        first_failure = Some(\"init designation frame tally overflowed\");",
            "        let _ = 0;",
        ),
    ] {
        let original = source(sources, path);
        assert!(original.contains(needle), "mutation needle missing in {path}: {needle}");
        let mutated = with_replaced_source(sources, path, original.replacen(needle, replacement, 1));
        assert!(
            validate_frame_tally_oracles(&mutated).is_err(),
            "validator stayed green with {needle} weakened in {path}"
        );
    }
}

/// DEV-242(3d): the two frame verdicts #3536 left on the global used count.
/// init_designation's unpublished-construction commit leg read it at four
/// points through its own helper (`unpublished.rs`), and init_group_refusal
/// compared it across the whole oracle; 4 and 3 of 50 service-sequence boots
/// at cd5b55bca failed them with the frame tally around the same code keeping
/// nothing. Both now read their own window's tally.
fn validate_commit_leg_and_group_refusal_tallies(
    sources: &[(String, String)],
) -> Result<(), String> {
    let find = |path: &str| {
        sources
            .iter()
            .find(|(candidate, _)| candidate == path)
            .map(|(_, text)| text.as_str())
            .ok_or(format!("missing {path}"))
    };
    let tally = find("kernel/src/memory/frame_tally.rs")?;
    let unpublished = find("kernel/src/process/unpublished.rs")?;
    let provider = find("kernel/src/tracing/providers/teardown.rs")?;
    let collapsed = |text: &str| {
        text.lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .flat_map(str::split_whitespace)
            .collect::<Vec<_>>()
            .join(" ")
    };

    // The window reads its armed tally without closing it.
    if !collapsed(tally).contains("pub fn reading(&self) -> Reading { self.tally.reading() }") {
        return Err("OracleWindow lost its armed reading".to_owned());
    }

    // The commit leg reads the caller's window at each of its four steps.
    let leg = collapsed(function_body(unpublished, "commit_preserves_live_table_for_gate"));
    for required in [
        "window: &crate::memory::frame_tally::OracleWindow,",
        "let before = window.reading(); let page_table = ProcessPageTable::new().ok()?; let constructed = window.reading();",
        "let mut process = guard.commit(); let committed = window.reading();",
        "drop(UnpublishedPageTable::from_box(page_table?, GATE_PID)); let released = window.reading();",
        "Some([before, constructed, committed, released])",
    ] {
        if !leg.contains(required) {
            return Err(format!("the commit leg lost {required}"));
        }
    }
    for global in ["used_frames()", "memory_stats()", "free_list_len_for_gate()"] {
        if leg.contains(global) || unpublished.contains(&format!("fn {}", global.trim_end_matches("()"))) {
            return Err(format!("the commit leg reads the global used count again ({global})"));
        }
    }

    // init_designation: the leg runs in its own window, after the
    // construction custody counters are read and before the designation
    // window opens; commit moves the tally by 0 frames, construction plus
    // release by 0, and construction takes at least 1 frame (the root).
    let init = collapsed(function_body(provider, "init_designation_oracle_test"));
    for required in [
        "let commit_window = match crate::memory::frame_tally::OracleWindow::open() {",
        "crate::process::unpublished::commit_preserves_live_table_for_gate(&commit_window);",
        "let commit_window = commit_window.close();",
        "(reading.live() - structure + unreturned) as i64 - foreign as i64",
        "let foreign = reading.foreign.iter().sum::<u64>() - reading.foreign[KERNEL_STACKS];",
        "constructed.taken.iter().sum::<u64>() - before.taken.iter().sum::<u64>(), commit_net(&committed) - commit_net(&constructed), commit_net(&released) - commit_net(&before),",
        "commit_moved.abs() + commit_release_residual.abs()",
        "if commit_window.reading.overflowed && first_failure.is_none() {",
        "if commit_window.foreign_beyond_stacks() != 0 && first_failure.is_none() {",
        "if commit_table_taken == 0 && first_failure.is_none() {",
        "if commit_window.kept() != 0 && first_failure.is_none() {",
        "if construct_commit_balance != 0 && first_failure.is_none() {",
    ] {
        if !init.contains(required) {
            return Err(format!("init_designation's commit leg lost {required}"));
        }
    }
    let custody = init.find("let construct_roots_retired = PT_ROOTS_RETIRED.aggregate()");
    let opened = init.find("let commit_window = match crate::memory::frame_tally::OracleWindow::open() {");
    let closed = init.find("let commit_window = commit_window.close();");
    let designation = init.find("let designation_window = match crate::memory::frame_tally::OracleWindow::open() {");
    match (custody, opened, closed, designation) {
        (Some(custody), Some(opened), Some(closed), Some(designation))
            if custody < opened && opened < closed && closed < designation => {}
        _ => return Err("init_designation's commit window is out of order".to_owned()),
    }

    // init_group_refusal: the whole oracle is one window.
    let group = collapsed(function_body(provider, "init_group_refusal_oracle_test"));
    for required in [
        "let window = match crate::memory::frame_tally::OracleWindow::open() {",
        "let window = window.close();",
        "let balance = window.kept() as i64;",
        "if window.reading.overflowed && first_failure.is_none() {",
        "if window.foreign_beyond_stacks() != 0 && first_failure.is_none() {",
        "if balance != 0 && first_failure.is_none() {",
    ] {
        if !group.contains(required) {
            return Err(format!("init_group_refusal lost {required}"));
        }
    }
    let opened = group.find("let window = match crate::memory::frame_tally::OracleWindow::open() {");
    let rows = group.find("let rows_before = manager.process_count();");
    let cleared = group.find("retired_rows.clear();");
    let closed = group.find("let window = window.close();");
    match (opened, rows, cleared, closed) {
        (Some(opened), Some(rows), Some(cleared), Some(closed))
            if opened < rows && rows < cleared && cleared < closed => {}
        _ => return Err("init_group_refusal's window does not cover the oracle".to_owned()),
    }
    if group.contains("frame_allocator_used_frames()") {
        return Err("init_group_refusal reads the global used count again".to_owned());
    }
    Ok(())
}

#[test]
fn commit_leg_and_group_refusal_judge_their_own_frames() {
    let sources = rust_sources_below("kernel/src");
    validate_commit_leg_and_group_refusal_tallies(sources).unwrap_or_else(|reason| panic!("{reason}"));

    // Each weakening below turns the validator red.
    for (path, needle, replacement) in [
        (
            "kernel/src/process/unpublished.rs",
            "let committed = window.reading();",
            "let committed = constructed;",
        ),
        (
            "kernel/src/process/unpublished.rs",
            "let released = window.reading();",
            "let released = before;",
        ),
        (
            "kernel/src/tracing/providers/teardown.rs",
            "commit_moved.abs() + commit_release_residual.abs()",
            "commit_moved + commit_release_residual",
        ),
        (
            "kernel/src/tracing/providers/teardown.rs",
            "    if commit_window.kept() != 0 && first_failure.is_none() {",
            "    if commit_window.kept() != 0 && false {",
        ),
        (
            "kernel/src/tracing/providers/teardown.rs",
            "    if commit_table_taken == 0 && first_failure.is_none() {",
            "    if commit_table_taken == 0 && false {",
        ),
        (
            "kernel/src/tracing/providers/teardown.rs",
            "(reading.live() - structure + unreturned) as i64 - foreign as i64",
            "(reading.live() - structure) as i64",
        ),
        (
            "kernel/src/tracing/providers/teardown.rs",
            "    let balance = window.kept() as i64;\n    if window.reading.overflowed && first_failure.is_none() {\n        first_failure = Some(\"init group refusal",
            "    let balance = 0i64;\n    if window.reading.overflowed && first_failure.is_none() {\n        first_failure = Some(\"init group refusal",
        ),
        (
            "kernel/src/tracing/providers/teardown.rs",
            "    if window.foreign_beyond_stacks() != 0 && first_failure.is_none() {\n        first_failure = Some(\"init group refusal",
            "    if false {\n        first_failure = Some(\"init group refusal",
        ),
    ] {
        let original = source(sources, path);
        assert!(original.contains(needle), "mutation needle missing in {path}: {needle}");
        let mutated = with_replaced_source(sources, path, original.replacen(needle, replacement, 1));
        assert!(
            validate_commit_leg_and_group_refusal_tallies(&mutated).is_err(),
            "validator stayed green with {needle} weakened in {path}"
        );
    }
    // The leg's old shape: its own used-frame helper.
    let original = source(sources, "kernel/src/process/unpublished.rs");
    let old_shape = original.replacen(
        "let before = window.reading();",
        "let before = window.reading(); let _ = used_frames();",
        1,
    );
    let mutated = with_replaced_source(sources, "kernel/src/process/unpublished.rs", old_shape);
    assert!(validate_commit_leg_and_group_refusal_tallies(&mutated).is_err());
}

/// The `name=` fields of the first `[<marker>:<arch>:...]` text in `text`, in order.
fn marker_fields(text: &str, marker: &str) -> Option<Vec<String>> {
    let start = text.find(&format!("[{marker}:"))?;
    let rest = &text[start..];
    let end = rest.find(']')?;
    Some(
        rest[..end]
            .split(':')
            .filter_map(|part| part.split_once('=').map(|(name, _)| name.to_owned()))
            .collect(),
    )
}

/// The boot gates match the init oracles' markers literally (the strict
/// ARM64 gate as a whole line), so the provider's format strings must print
/// exactly the fields the gates pin, in their order. Diagnostics go on lines
/// of their own.
fn validate_init_marker_formats(sources: &[(String, String)], gates: &[(&str, String)]) -> Result<(), String> {
    let provider = source(sources, "kernel/src/tracing/providers/teardown.rs");
    for marker in ["INIT_DESIGNATION_ORACLE", "INIT_GROUP_REFUSAL_ORACLE"] {
        let printed = marker_fields(provider, marker).ok_or(format!("the provider lost {marker}"))?;
        let mut pinned_by = 0;
        for (gate, text) in gates {
            let Some(pinned) = marker_fields(text, marker) else {
                continue;
            };
            pinned_by += 1;
            if pinned != printed {
                return Err(format!(
                    "{gate} pins {marker} fields {pinned:?}, the provider prints {printed:?}"
                ));
            }
        }
        if pinned_by == 0 {
            return Err(format!("no gate pins {marker}"));
        }
    }
    Ok(())
}

#[test]
fn init_oracle_markers_print_the_fields_the_gates_pin() {
    let sources = rust_sources_below("kernel/src");
    let gates: Vec<(&str, String)> = [
        "docker/qemu/run-aarch64-boot-test-strict.sh",
        "docker/qemu/run-aarch64-full-test.sh",
        "docker/qemu/run-aarch64-boot-test-native.sh",
        "docker/qemu/run-x86-boot-tests.sh",
    ]
    .into_iter()
    .map(|gate| (gate, fs::read_to_string(repo_root().join(gate)).expect("read gate")))
    .collect();
    validate_init_marker_formats(sources, &gates).unwrap_or_else(|reason| panic!("{reason}"));

    // A field inserted into the designation marker turns it red.
    let original = source(sources, "kernel/src/tracing/providers/teardown.rs");
    let needle = ":construct_commit_balance={}:refused={}";
    assert!(original.contains(needle), "mutation needle missing: {needle}");
    let mutated = with_replaced_source(
        sources,
        "kernel/src/tracing/providers/teardown.rs",
        original.replacen(needle, ":construct_commit_balance={}:extra={}:refused={}", 1),
    );
    assert!(validate_init_marker_formats(&mutated, &gates).is_err());
}

/// DEV-244(3): creating_dispatch_refusal and clone_admission_oracle count
/// their own frames with a frame tally, not the global frames-in-use count,
/// which other CPUs' kernel stacks and slab pages move between two reads.
/// The ARM64 frame-custody gate keeps its global free count and runs where
/// only its own frames move it: on the boot CPU, before the secondary CPUs
/// and the scheduler start.
fn validate_custody_tally_oracles(sources: &[(String, String)]) -> Result<(), String> {
    let find = |path: &str| {
        sources
            .iter()
            .find(|(candidate, _)| candidate == path)
            .map(|(_, text)| text.as_str())
            .ok_or(format!("missing {path}"))
    };
    let provider = find("kernel/src/tracing/providers/teardown.rs")?;
    let fixture = find("kernel/src/memory/frame_allocator_tests.rs")?;
    let allocator = find("kernel/src/memory/frame_allocator.rs")?;
    let tally = find("kernel/src/memory/frame_tally.rs")?;
    let boot = find("kernel/src/main_aarch64.rs")?;
    // Whitespace collapsed and whole-line comments dropped.
    let collapsed = |text: &str| {
        text.lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .flat_map(str::split_whitespace)
            .collect::<Vec<_>>()
            .join(" ")
    };
    let ordered = |text: &str, first: &str, second: &str| match (text.find(first), text.find(second)) {
        (Some(first), Some(second)) => first < second,
        _ => false,
    };

    // creating_dispatch_refusal: the window opens before the probe row is
    // created and closes after the settle loop; its residual is the
    // window's kept frames, with no foreign return beyond kernel stacks, and
    // the tally saw the probe's table, leaf and kernel-stack frames.
    let creating = collapsed(function_body(provider, "creating_dispatch_refusal_test"));
    const CREATING_OPEN: &str = "let window = match crate::memory::frame_tally::OracleWindow::open() {";
    const CREATING_CLOSE: &str = "let window = window.close(); window.print(\"CREATING_DISPATCH\");";
    // The whole settle loop, then the close: no statement of the settle runs
    // after the tally is read.
    const CREATING_SETTLE_THEN_CLOSE: &str = "let settle_deadline = retirement_oracle_quiesce_deadline(); let mut settle_rounds = 0u64; let mut stable_rounds = 0u64; let mut settle_sample = reclaim_progress_sample(); let mut settle_timed_out = false; loop { let grace_target = crate::task::scheduler::retirement_grace_target(); crate::task::scheduler::nudge_retirement_grace_for_test(); let grace_elapsed = loop { if crate::task::scheduler::retirement_grace_elapsed(&grace_target) { break true; } if retirement_oracle_clock_now() >= settle_deadline { break false; } core::hint::spin_loop(); }; if !grace_elapsed { settle_timed_out = true; break; } crate::task::process_task::boot_reclaim_deferred_process_resources(); crate::task::scheduler::reclaim_terminated_threads(); core::sync::atomic::fence(Ordering::Acquire); let next_sample = reclaim_progress_sample(); settle_rounds = settle_rounds.saturating_add(1); if crate::task::process_task::boot_reclaim_queue_census() == (0, 0) && next_sample == settle_sample { stable_rounds = stable_rounds.saturating_add(1); if stable_rounds >= 3 { break; } } else { stable_rounds = 0; } settle_sample = next_sample; if retirement_oracle_clock_now() >= settle_deadline { settle_timed_out = true; break; } core::hint::spin_loop(); } core::sync::atomic::fence(Ordering::Acquire); let window = window.close(); window.print(\"CREATING_DISPATCH\");";
    for required in [
        CREATING_OPEN,
        CREATING_CLOSE,
        "let user_stack_residual = window.kept() as i64;",
        "if window.reading.overflowed && first_failure.is_none() { first_failure = Some(\"creating-dispatch frame tally overflowed\"); }",
        "if window.foreign_beyond_stacks() != 0 && first_failure.is_none() { first_failure = Some(\"creating-dispatch returned a frame it did not claim\"); }",
        "let tally_kernel_stacks = window.reading.taken[crate::memory::frame_tally::KERNEL_STACKS]; if (window.reading.taken.iter().sum::<u64>() - tally_kernel_stacks < table_frames_returned_delta + leaf_frames_returned_delta || window.reading.returned[crate::memory::frame_tally::KERNEL_STACKS] != crate::memory::kernel_stack::KERNEL_STACK_PAGES) && first_failure.is_none() { first_failure = Some(\"creating-dispatch frame tally missed the probe's frames\"); }",
        "if user_stack_residual != EXPECTED_USER_STACK_RESIDUAL && first_failure.is_none() { first_failure = Some(\"creating-dispatch user-stack residual changed\"); }",
        // Item i: the row that owns the probe's kernel stack is dropped only
        // after the probe has left that stack, and a refused stack drop in
        // the window fails by name.
        "let kstack_drops_refused_before = crate::memory::kernel_stack::kernel_stack_pool_counters().drop_refused_live;",
        "( thread_id, root, kernel_stack_top.as_u64(), Box::new(scheduler_thread), )",
        "let off_stack_deadline = retirement_oracle_quiesce_deadline(); while crate::memory::kernel_stack::is_kernel_stack_slot_live(probe_stack_top) && retirement_oracle_clock_now() < off_stack_deadline { core::hint::spin_loop(); } let probe_left_stack = !crate::memory::kernel_stack::is_kernel_stack_slot_live(probe_stack_top); if !probe_left_stack && first_failure.is_none() { first_failure = Some(\"creating-dispatch probe did not leave its kernel stack\"); } let mut retirement_blockers = [true; 3]; if probe_left_stack { if let Err(reason) = retire_and_remove_owned_row(pid, probe_reference_clear, &mut retirement_blockers)",
        "if crate::memory::kernel_stack::kernel_stack_pool_counters().drop_refused_live != kstack_drops_refused_before && first_failure.is_none() { first_failure = Some(\"creating-dispatch dropped a kernel stack a CPU was still on\"); }",
    ] {
        if !creating.contains(required) {
            return Err(format!("creating_dispatch_refusal lost {required}"));
        }
    }
    if !ordered(&creating, CREATING_OPEN, "manager.create_process(")
        || !creating.contains(CREATING_SETTLE_THEN_CLOSE)
    {
        return Err("creating_dispatch_refusal's tally window no longer spans the operation".to_owned());
    }
    if creating.matches("OracleWindow::open()").count() != 1 || creating.contains("frame_allocator_used_frames()") {
        return Err("creating_dispatch_refusal reads the global used count again".to_owned());
    }

    // clone_admission_oracle: the window opens before row A's PID and closes
    // after both rows' deferred cleanup; the balance is its kept frames.
    let clone = collapsed(function_body(provider, "clone_admission_oracle_test"));
    const CLONE_OPEN: &str = "let window = match crate::memory::frame_tally::OracleWindow::open() {";
    const CLONE_CLOSE: &str = "let window = window.close(); window.print(\"CLONE_ADMISSION\");";
    // The whole quiesce loop, then the counters and the close.
    const CLONE_QUIESCE_THEN_CLOSE: &str = "let quiesce_deadline = retirement_oracle_quiesce_deadline(); while [row_a_pid, row_b_pid].iter().any(|pid| { crate::task::process_task::boot_reclaim_locations(pid.as_u64()) != (false, false) }) { crate::task::scheduler::nudge_retirement_grace_for_test(); let boundary_deadline = retirement_oracle_clock_now().saturating_add(retirement_oracle_clock_delta(1)); while retirement_oracle_clock_now() < boundary_deadline { core::hint::spin_loop(); } crate::task::process_task::boot_reclaim_deferred_process_resources(); if retirement_oracle_clock_now() >= quiesce_deadline { if first_failure.is_none() { first_failure = Some(\"clone admission deferred cleanup did not quiesce\"); } break; } } core::sync::atomic::fence(Ordering::Acquire); let admitted = clone_admission_admitted().saturating_sub(admitted_before); let refused = clone_admission_refused().saturating_sub(refused_before); let creating_refused = creating_refused_count().saturating_sub(creating_before); let window = window.close(); window.print(\"CLONE_ADMISSION\");";
    for required in [
        CLONE_OPEN,
        CLONE_CLOSE,
        "let balance = window.kept() as i64;",
        "if window.reading.overflowed && first_failure.is_none() { first_failure = Some(\"clone admission frame tally overflowed\"); }",
        "if window.foreign_beyond_stacks() != 0 && first_failure.is_none() { first_failure = Some(\"clone admission returned a frame it did not claim\"); }",
        "if balance != 0 && first_failure.is_none() { first_failure = Some(\"clone admission oracle did not return frame accounting to baseline\"); }",
    ] {
        if !clone.contains(required) {
            return Err(format!("clone_admission_oracle lost {required}"));
        }
    }
    if !ordered(&clone, CLONE_OPEN, "let row_a_pid = manager.allocate_pid();")
        || !clone.contains(CLONE_QUIESCE_THEN_CLOSE)
    {
        return Err("clone_admission_oracle's tally window no longer spans the operation".to_owned());
    }
    if clone.matches("OracleWindow::open()").count() != 1 || clone.contains("frame_allocator_used_frames()") {
        return Err("clone_admission_oracle reads the global used count again".to_owned());
    }
    // The pinned spans are plain code: no block comment can hold a copy of
    // them, and no macro other than serial_println! can reorder them.
    let plain = |body: &str| {
        // Spaces out, so `name! {` reads as `name!{`.
        let body = &body.replace(' ', "");
        !body.contains("/*")
            && body.match_indices("!(").all(|(at, _)| {
                let ident: String = body[..at]
                    .chars()
                    .rev()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                ident.is_empty() || ident == "nltnirp_laires"
            })
            && !body.contains("![")
            && !body.contains("!{")
    };
    if !plain(&creating) || !plain(&clone) {
        return Err("a custody oracle's pinned span is inside a comment or macro".to_owned());
    }

    // tally_class has its 3 arms (the heap's 3 files are left out), and a
    // return the allocator accepts reaches a free list with no condition
    // between the tally's note and the list, so the tally's returned count
    // stands for a published frame.
    if !collapsed(function_body(tally, "tally_class")).ends_with(
        "{ match file { Some(file) if HEAP_FILES.contains(&file) => None, Some(KVA_FILE) => Some(KVA_STRUCTURE), _ => Some(class), } }",
    ) {
        return Err("the tally's classes gained an arm".to_owned());
    }
    if !collapsed(function_body(allocator, "return_lease")).contains(
        "if outcome == ReturnOutcome::Returned { let wait = frame_ctx() != Ctx::Atomic; tally_return(frame, site); crate::arch_without_interrupts(|| { page_cache_cpu::free(meta, &KernelZones, &KernelCaches, super::kmem::named_cpu(), frame, wait) }); } counted(outcome)",
    ) {
        return Err("return_lease no longer lists every return it tallies".to_owned());
    }
    if !collapsed(function_body(allocator, "return_block")).contains(
        "Ok((pfn, order)) => { let site = tally_site(meta, pfn); if tally_armed() { for frame in pfn..pfn + (1 << order) { tally_return(frame, site); } } let zone = meta.entry(pfn).map_or(DMA32, |entry| entry.zone() as usize); KernelZones.with(zone, true, |z| z.free(meta, pfn, order)); counted(ReturnOutcome::Returned) }",
    ) {
        return Err("return_block no longer lists every block it tallies".to_owned());
    }
    // The free lists are blind to a frame's owner and site, so they cannot
    // drop the returns of one owner class the tally has already counted.
    for path in ["kernel/src/memory/page_cache_cpu.rs", "kernel/src/memory/buddy.rs", "kernel/src/memory/zone.rs"] {
        let code = collapsed(find(path)?);
        if code.contains("owner") || code.contains("site") {
            return Err(format!("{path} reads a frame's owner or site"));
        }
    }

    // The ARM64 frame-custody gate runs on the boot CPU, interrupts masked,
    // after its page cache is published and before the scheduler and the
    // secondary CPUs; the registered test reports that verdict.
    let main = collapsed(function_body(boot, "kernel_main"));
    const RUNNER: &str = "kernel::memory::kmem::register_cpu(); #[cfg(feature = \"boot_tests\")] kernel::memory::frame_allocator::run_aarch64_frame_custody_gate();";
    if main.matches("run_aarch64_frame_custody_gate()").count() != 1
        || !main.contains(RUNNER)
        || !ordered(&main, RUNNER, "init_scheduler();")
        || !ordered(&main, RUNNER, "smp::release_cpu(")
    {
        return Err("ARM64 no longer runs the frame-custody gate on the boot CPU alone".to_owned());
    }
    let runner = collapsed(function_body(fixture, "run_aarch64_frame_custody_gate"));
    if !runner.contains("let verdict = crate::arch_without_interrupts(frame_custody_refusal_gate_test); BOOT_CPU_VERDICT.call_once(|| verdict);")
        || fixture.matches("BOOT_CPU_VERDICT.call_once(").count() != 1
    {
        return Err("the ARM64 boot-CPU run no longer records the gate's own verdict".to_owned());
    }
    let gate = collapsed(function_body(fixture, "frame_custody_refusal_gate_test"));
    if !gate.contains("{ #[cfg(target_arch = \"aarch64\")] if let Some(verdict) = BOOT_CPU_VERDICT.get() { return *verdict; } let start = counters();")
        || gate.matches("free_list_len_for_gate()").count() != 9
        || gate.matches("free_list_len_for_gate").count() != 9
        || gate.matches("free_before").count() != 9
        || gate.matches("let free_before = free_list_len_for_gate();").count() != 4
        || !gate.contains("if return_block(whole) != ReturnOutcome::Returned || free_list_len_for_gate() != free_before { return TestResult::Fail(\"E: block return was not exact\"); }")
        || !gate.contains("if outcome != ReturnOutcome::Returned || index != 4 || returned != 4 || free_list_len_for_gate() != free_before { return TestResult::Fail(\"E: split block frames did not return one at a time\"); }")
    {
        return Err("the frame-custody gate no longer reports the boot-CPU run of its global-count steps".to_owned());
    }
    Ok(())
}

#[test]
fn custody_oracles_judge_their_own_frames() {
    let sources = rust_sources_below("kernel/src");
    validate_custody_tally_oracles(sources).unwrap_or_else(|reason| panic!("{reason}"));

    const PROVIDER: &str = "kernel/src/tracing/providers/teardown.rs";
    const FIXTURE: &str = "kernel/src/memory/frame_allocator_tests.rs";
    const ALLOCATOR: &str = "kernel/src/memory/frame_allocator.rs";
    // Each weakening below, one or two replacements, turns the validator red.
    let window_open = "    // DEV-244(3): the residual counts the frames this thread claims in the\n    // window (`frame_tally`), not the global used count, which other test\n    // threads' kernel stacks and slab pages move.\n    let window = match crate::memory::frame_tally::OracleWindow::open() {\n        Ok(window) => window,\n        Err(reason) => return TestResult::Fail(reason),\n    };\n";
    for steps in [
        vec![(PROVIDER, "let user_stack_residual = window.kept() as i64;", "let user_stack_residual = frame_allocator_used_frames() as i64;")],
        vec![(PROVIDER, "        first_failure = Some(\"creating-dispatch returned a frame it did not claim\");", "        let _ = 0;")],
        vec![(PROVIDER, "            != crate::memory::kernel_stack::KERNEL_STACK_PAGES)", "            == u64::MAX)")],
        vec![(PROVIDER, "window.reading.taken.iter().sum::<u64>() - tally_kernel_stacks", "window.reading.taken.iter().sum::<u64>()")],
        vec![(PROVIDER, "let balance = window.kept() as i64;", "let balance = window.used_delta - window.heap_delta;")],
        vec![(PROVIDER, "        first_failure = Some(\"clone admission returned a frame it did not claim\");", "        let _ = 0;")],
        vec![(PROVIDER, "        first_failure = Some(\"clone admission oracle did not return frame accounting to baseline\");", "        let _ = balance;")],
        // The clone window opened just before it closes: an empty window.
        vec![
            (PROVIDER, "    // DEV-244(3): the balance counts the frames this thread claims in the\n    // window (`frame_tally`), not the global used count, which other test\n    // threads' kernel stacks and slab pages move.\n    let window = match crate::memory::frame_tally::OracleWindow::open() {\n        Ok(window) => window,\n        Err(reason) => return TestResult::Fail(reason),\n    };\n", ""),
            (PROVIDER, "    let window = window.close();\n    window.print(\"CLONE_ADMISSION\");", "    let window = match crate::memory::frame_tally::OracleWindow::open() {\n        Ok(window) => window,\n        Err(reason) => return TestResult::Fail(reason),\n    };\n    let window = window.close();\n    window.print(\"CLONE_ADMISSION\");"),
        ],
        // The creating-dispatch window opened after the probe row exists.
        vec![
            (PROVIDER, window_open, ""),
            (PROVIDER, "    PROBE_DISPATCHED.store(false, Ordering::Release);\n", "    let window = match crate::memory::frame_tally::OracleWindow::open() {\n        Ok(window) => window,\n        Err(reason) => return TestResult::Fail(reason),\n    };\n    PROBE_DISPATCHED.store(false, Ordering::Release);\n"),
        ],
        vec![("kernel/src/memory/frame_tally.rs", "        Some(file) if HEAP_FILES.contains(&file) => None,", "        Some(file) if file.ends_with(\"manager.rs\") => None,\n        Some(file) if HEAP_FILES.contains(&file) => None,")],
        vec![(ALLOCATOR, "        tally_return(frame, site);\n        crate::arch_without_interrupts(|| {", "        tally_return(frame, site);\n        if frame % 2 == 0 { return counted(outcome); }\n        crate::arch_without_interrupts(|| {")],
        vec![("kernel/src/main_aarch64.rs", "    #[cfg(feature = \"boot_tests\")]\n    kernel::memory::frame_allocator::run_aarch64_frame_custody_gate();\n", "")],
        vec![(FIXTURE, "BOOT_CPU_VERDICT.call_once(|| verdict);", "BOOT_CPU_VERDICT.call_once(|| TestResult::Pass);")],
        vec![(FIXTURE, "crate::arch_without_interrupts(frame_custody_refusal_gate_test)", "frame_custody_refusal_gate_test()")],
        vec![(FIXTURE, "        || free_list_len_for_gate() != free_before + 1\n", "")],
        // Follow-up review: the creating-dispatch close moved up to the
        // settle loop's first statement.
        vec![
            (PROVIDER, "    let window = window.close();\n    window.print(\"CREATING_DISPATCH\");\n", ""),
            (PROVIDER, "    let settle_deadline = retirement_oracle_quiesce_deadline();\n    let mut settle_rounds = 0u64;", "    let settle_deadline = retirement_oracle_quiesce_deadline();\n    let window = window.close();\n    window.print(\"CREATING_DISPATCH\");\n    let mut settle_rounds = 0u64;"),
        ],
        // Follow-up review: the clone quiesce loop in a closure run after the close.
        vec![
            (PROVIDER, "    let quiesce_deadline = retirement_oracle_quiesce_deadline();\n    while [row_a_pid, row_b_pid]", "    let quiesce_deadline = retirement_oracle_quiesce_deadline();\n    let mut quiesce = || while [row_a_pid, row_b_pid]"),
            (PROVIDER, "    window.print(\"CLONE_ADMISSION\");\n", "    window.print(\"CLONE_ADMISSION\");\n    quiesce();\n"),
        ],
        // Follow-up review: E accepts an extra free-frame credit.
        vec![(FIXTURE, "if return_block(whole) != ReturnOutcome::Returned || free_list_len_for_gate() != free_before {", "if return_block(whole) != ReturnOutcome::Returned || free_list_len_for_gate() < free_before {")],
        vec![(FIXTURE, "returned != 4 || free_list_len_for_gate() != free_before {", "returned != 4 || free_list_len_for_gate() < free_before {")],
        // Round 3: the clone span inside a reordering macro invocation.
        vec![
            (PROVIDER, "    let quiesce_deadline = retirement_oracle_quiesce_deadline();\n    while [row_a_pid, row_b_pid]", "    close_first!(let quiesce_deadline = retirement_oracle_quiesce_deadline();\n    while [row_a_pid, row_b_pid]"),
            (PROVIDER, "    window.print(\"CLONE_ADMISSION\");\n", "    window.print(\"CLONE_ADMISSION\"););\n"),
        ],
        // Round 3: a copy of the creating span in a block comment.
        vec![(PROVIDER, "    let window = window.close();\n    window.print(\"CREATING_DISPATCH\");\n", "    /* let window = window.close(); */\n    let window = window.close();\n    window.print(\"CREATING_DISPATCH\");\n")],
        // Round 4: the whole clone span kept intact inside a block comment,
        // the live close earlier: only the plain-code guard rejects it.
        vec![
            (PROVIDER, "    let quiesce_deadline = retirement_oracle_quiesce_deadline();\n    while [row_a_pid, row_b_pid]", "    /* let quiesce_deadline = retirement_oracle_quiesce_deadline();\n    while [row_a_pid, row_b_pid]"),
            (PROVIDER, "    window.print(\"CLONE_ADMISSION\");\n", "    window.print(\"CLONE_ADMISSION\"); */\n"),
        ],
        // Round 4: the clone span inside a brace-delimited macro, spaced.
        vec![
            (PROVIDER, "    let quiesce_deadline = retirement_oracle_quiesce_deadline();\n    while [row_a_pid, row_b_pid]", "    close_first! { let quiesce_deadline = retirement_oracle_quiesce_deadline();\n    while [row_a_pid, row_b_pid]"),
            (PROVIDER, "    window.print(\"CLONE_ADMISSION\");\n", "    window.print(\"CLONE_ADMISSION\"); }\n"),
        ],
        // Item i: the row dropped without waiting for the probe to leave its stack.
        vec![(PROVIDER, "    while crate::memory::kernel_stack::is_kernel_stack_slot_live(probe_stack_top)\n        && retirement_oracle_clock_now() < off_stack_deadline\n", "    while false\n        && retirement_oracle_clock_now() < off_stack_deadline\n")],
        // Item i review: the row retired on the timeout path too.
        vec![(PROVIDER, "    if probe_left_stack {\n        if let Err(reason) =", "    if probe_left_stack || true {\n        if let Err(reason) =")],
        // Item i: a refused stack drop no longer named.
        vec![(PROVIDER, "        first_failure = Some(\"creating-dispatch dropped a kernel stack a CPU was still on\");", "        let _ = 0;")],
        // Round 4: the split return judged against a post-return baseline.
        vec![(FIXTURE, "    if outcome != ReturnOutcome::Returned || index != 4 || returned != 4 || free_list_len_for_gate() != free_before {", "    let free_before = memory_stats().free_frames;\n    if outcome != ReturnOutcome::Returned || index != 4 || returned != 4 || free_list_len_for_gate() != free_before {")],
        // Round 3: E's free count read through an alias.
        vec![(FIXTURE, "    let mut frames = [None; 4];\n", "    let read_free = free_list_len_for_gate;\n    let mut frames = [None; 4];\n")],
        // Round 3: an owner read in associated-function form.
        vec![("kernel/src/memory/page_cache_cpu.rs", "    let Some(meta) = map.entry(pfn) else { return };\n    let (zone, class)", "    let Some(meta) = map.entry(pfn) else { return };\n    if super::frame_meta::FrameMeta::owner(meta) == 1 { return; }\n    let (zone, class)")],
        // Follow-up review: the page-cache free drops one owner's returns.
        vec![("kernel/src/memory/page_cache_cpu.rs", "    let Some(meta) = map.entry(pfn) else { return };\n    let (zone, class)", "    let Some(meta) = map.entry(pfn) else { return };\n    if meta.owner() == 1 { return; }\n    let (zone, class)")],
    ] {
        let mut mutated: Vec<(String, String)> = sources.to_vec();
        for &(path, needle, replacement) in &steps {
            let original = source(&mutated, path).to_owned();
            assert!(original.contains(needle), "mutation needle missing in {path}: {needle}");
            mutated = with_replaced_source(&mutated, path, original.replacen(needle, replacement, 1));
        }
        assert!(
            validate_custody_tally_oracles(&mutated).is_err(),
            "validator stayed green with {steps:?}"
        );
    }
}

/// DEV-248(4): the x86 exec cohort (`exec_supersede_cohort_test`) judges
/// both of its frame verdicts, the failed execs' and the cohort's, by a frame
/// tally of its own thread (#3536's `OracleWindow`), not the global
/// frames-in-use count, which heap growth (#3302) and other CPUs' frames move.
/// Each window keeps 0 frames outside the KVA-structure pages it holds with
/// no release noted (heap frames are kmem's own accounting and outside a
/// tally), returns no frame it did not claim (kernel stacks exempt), does not
/// overflow, and saw the frames the operation takes.
fn validate_exec_cohort_tally(sources: &[(String, String)]) -> Result<(), String> {
    let provider = sources
        .iter()
        .find(|(candidate, _)| candidate == "kernel/src/tracing/providers/teardown.rs")
        .map(|(_, text)| text.as_str())
        .ok_or("missing teardown.rs")?;
    // Whitespace collapsed and whole-line comments dropped, string literals
    // kept (the failure messages are pinned).
    let collapsed = |text: &str| {
        text.lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .flat_map(str::split_whitespace)
            .collect::<Vec<_>>()
            .join(" ")
    };
    let cohort = collapsed(function_body(provider, "exec_supersede_cohort_test"));
    let at = |needle: &str| cohort.find(needle).ok_or(format!("exec cohort lost {needle}"));

    // The failed-exec window opens before the two execs, with the custody
    // reads it is judged against, and closes as soon as they return. The
    // corrupt image stops the argv exec in `prepare_exec_image`.
    const FAILED_OPEN: &str = "let failed_window = match crate::memory::frame_tally::OracleWindow::open() { Ok(window) => window, Err(reason) => return TestResult::Fail(reason), }; let failed_roots_before = PT_ROOTS_RETIRED.aggregate(); let failed_tables_before = PT_TABLE_FRAMES_RETURNED.aggregate(); let failed_leaves_before = LEAF_FRAMES_RETURNED.aggregate();";
    const FAILED_CLOSE: &str = "(plain, plain_kept, with_argv, argv_kept, name_kept) }; let failed_window = failed_window.close(); failed_window.print(\"EXEC_FAILED_PROD\"); let balance = failed_window.kept() as i64; let failed_roots_retired = PT_ROOTS_RETIRED .aggregate() .saturating_sub(failed_roots_before); let failed_tables_returned = PT_TABLE_FRAMES_RETURNED .aggregate() .saturating_sub(failed_tables_before); let failed_leaves_returned = LEAF_FRAMES_RETURNED .aggregate() .saturating_sub(failed_leaves_before);";
    let failed_open = at(FAILED_OPEN)?;
    let failed_close = at(FAILED_CLOSE)?;
    let plain_exec = at("manager.exec_process(parent_pid, &corrupt, Some(\"corrupt_exec\"), &mut closes);")?;
    let argv_exec = at("crate::process::manager::ProcessManager::prepare_exec_image( parent_pid, &corrupt,")?;
    let argv_commit = at("manager.exec_process_with_argv(parent_pid, &mut room);")?;
    if !(failed_open < plain_exec && plain_exec < argv_exec && argv_exec < argv_commit && argv_commit < failed_close) {
        return Err("the failed-exec tally window no longer spans both execs".to_owned());
    }
    for required in [
        "if failed_window.reading.overflowed { return TestResult::Fail(\"a failed x86 exec's frame tally overflowed\"); }",
        "if balance != 0 { return TestResult::Fail(\"a failed x86 exec did not return its half-built address space\"); }",
        "if failed_window.foreign_beyond_stacks() != 0 { return TestResult::Fail(\"a failed x86 exec returned a frame it did not claim\"); }",
        "let failed_tally_kernel_stacks = failed_window.reading.taken[crate::memory::frame_tally::KERNEL_STACKS]; if failed_roots_retired != 2 || failed_leaves_returned != 2 || failed_window.reading.taken.iter().sum::<u64>() - failed_tally_kernel_stacks < failed_tables_returned + failed_leaves_returned { return TestResult::Fail( \"a failed x86 exec's frame tally missed its half-built address space\", ); }",
    ] {
        at(required)?;
    }

    // The cohort window opens before the first fork and closes after the
    // whole quiesce loop; its balance is the window's kept frames.
    const COHORT_OPEN: &str = "let pid_counts_guard = reset_boot_test_pid_counts(); let cohort_window = match crate::memory::frame_tally::OracleWindow::open() { Ok(window) => window, Err(reason) => return TestResult::Fail(reason), }; let roots_retired_before = PT_ROOTS_RETIRED.aggregate();";
    const COHORT_QUIESCE_THEN_CLOSE: &str = "let quiesce_deadline = retirement_oracle_quiesce_deadline(); loop { crate::task::scheduler::nudge_retirement_grace_for_test(); let boundary_deadline = retirement_oracle_clock_now().saturating_add(retirement_oracle_clock_delta(1)); while retirement_oracle_clock_now() < boundary_deadline { core::hint::spin_loop(); } crate::task::process_task::boot_reclaim_deferred_process_resources(); if boot_test_pid_counts_complete(&child_pids) { break; } if retirement_oracle_clock_now() >= quiesce_deadline { break; } core::hint::spin_loop(); } core::sync::atomic::fence(Ordering::Acquire); let cohort_window = cohort_window.close(); cohort_window.print(\"EXEC_COHORT\");";
    let cohort_open = at(COHORT_OPEN)?;
    let cohort_close = at(COHORT_QUIESCE_THEN_CLOSE)?;
    let forks = at("for child_index in 0..EXEC_COHORT_CHILDREN {")?;
    if !(failed_close < cohort_open && cohort_open < forks && forks < cohort_close) {
        return Err("the cohort tally window no longer spans the cohort".to_owned());
    }
    for required in [
        "let allocator_balance = cohort_window.kept() as i64;",
        "if cohort_window.reading.overflowed { return TestResult::Fail(\"exec cohort frame tally overflowed\"); }",
        "if allocator_balance != 0 { return TestResult::Fail(\"exec cohort did not return frame accounting to baseline\"); }",
        "if cohort_window.foreign_beyond_stacks() != 0 { return TestResult::Fail(\"exec cohort returned a frame it did not claim\"); }",
        "let cohort_tally_kernel_stacks = cohort_window.reading.taken[crate::memory::frame_tally::KERNEL_STACKS]; if cohort_window.reading.taken.iter().sum::<u64>() - cohort_tally_kernel_stacks < table_frames_returned_delta + leaf_frames_returned_delta { return TestResult::Fail( \"exec cohort frame tally missed the cohort's table and leaf frames\", ); }",
    ] {
        at(required)?;
    }

    // One binding each: no later shadow replaces what a verdict or a pinned
    // marker reads, and no global count is read at all. A binding is the name
    // as a whole identifier on the pattern side of a `let`, `if let` or
    // `while let`: plain, typed, `mut`, tuple or struct pattern, with or
    // without outer attributes on the statement.
    let bindings = |name: &str| {
        let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
        // Outer attributes (`#[...]`, bracket-matched) off the front.
        fn strip_attributes(mut segment: &str) -> &str {
            loop {
                segment = segment.trim_start();
                if !segment.starts_with("#[") {
                    break segment;
                }
                let mut depth = 0usize;
                let mut close = None;
                for (index, c) in segment.char_indices() {
                    match c {
                        '[' => depth += 1,
                        ']' => {
                            depth -= 1;
                            if depth == 0 {
                                close = Some(index);
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                match close {
                    Some(index) => segment = &segment[index + 1..],
                    None => break segment,
                }
            }
        }
        let binds_here = |segment: &str| {
            let segment = strip_attributes(segment);
            ["let ", "let(", "if let ", "while let ", "else if let "]
                .iter()
                .any(|head| segment.starts_with(head))
                && !segment.contains('=')
        };
        cohort
            .match_indices(name)
            .filter(|&(at, _)| {
                let before = cohort[..at].chars().next_back().map_or(false, is_ident);
                let after = cohort[at + name.len()..].chars().next().map_or(false, is_ident);
                if before || after {
                    return false;
                }
                // From the nearest statement or block boundary back; a `{`
                // with no `=` or `;` after it may open a struct pattern, so
                // the walk continues past it.
                let mut end = at;
                loop {
                    let boundary = cohort[..end].rfind([';', '{', '}']);
                    let start = boundary.map_or(0, |index| index + 1);
                    let segment = &cohort[start..at];
                    if binds_here(segment) {
                        return true;
                    }
                    match boundary {
                        Some(index) if cohort[index..].starts_with('{') && !segment.contains('=') => end = index,
                        _ => return false,
                    }
                }
            })
            .count()
    };
    for (binding, count) in [
        ("failed_window", 2),
        ("cohort_window", 2),
        ("balance", 1),
        ("allocator_balance", 1),
        ("failed_roots_retired", 1),
        ("failed_tables_returned", 1),
        ("failed_leaves_returned", 1),
        ("table_frames_returned_delta", 1),
        ("leaf_frames_returned_delta", 1),
    ] {
        if bindings(binding) != count {
            return Err(format!("exec cohort binds {binding} other than {count} times"));
        }
    }
    if cohort.matches("OracleWindow::open()").count() != 2 {
        return Err("exec cohort opens other than 2 tally windows".to_owned());
    }
    for global in ["frame_allocator_used_frames", "memory_stats", "free_list_len_for_gate", ".used_delta", ".heap_delta"] {
        if cohort.contains(global) {
            return Err(format!("exec cohort reads the global count again: {global}"));
        }
    }

    // The two spans are plain code: no block comment, and no macro that
    // could reorder them.
    let plain = |span: &str| !span.contains("/*") && !span.contains("!(") && !span.contains("![") && !span.contains("!{") && !span.contains("! ");
    let failed_span = &cohort[failed_open..failed_close + FAILED_CLOSE.len()];
    let cohort_span = &cohort[cohort_open..cohort_close + COHORT_QUIESCE_THEN_CLOSE.len()];
    if !plain(failed_span) || !plain(cohort_span) {
        return Err("an exec cohort tally span is inside a comment or macro".to_owned());
    }
    Ok(())
}

#[test]
fn exec_cohort_judges_its_own_frames() {
    let sources = rust_sources_below("kernel/src");
    validate_exec_cohort_tally(sources).unwrap_or_else(|reason| panic!("{reason}"));

    const PROVIDER: &str = "kernel/src/tracing/providers/teardown.rs";
    const FAILED_CLOSE: &str = "    let failed_window = failed_window.close();\n    failed_window.print(\"EXEC_FAILED_PROD\");\n";
    const COHORT_OPEN: &str = "    let cohort_window = match crate::memory::frame_tally::OracleWindow::open() {\n        Ok(window) => window,\n        Err(reason) => return TestResult::Fail(reason),\n    };\n";
    const COHORT_CLOSE: &str = "    let cohort_window = cohort_window.close();\n    cohort_window.print(\"EXEC_COHORT\");\n";
    const COHORT_QUIESCE: &str = "    let quiesce_deadline = retirement_oracle_quiesce_deadline();\n    loop {\n        crate::task::scheduler::nudge_retirement_grace_for_test();\n        let boundary_deadline =\n            retirement_oracle_clock_now().saturating_add(retirement_oracle_clock_delta(1));\n        while retirement_oracle_clock_now() < boundary_deadline {\n            core::hint::spin_loop();\n        }\n        crate::task::process_task::boot_reclaim_deferred_process_resources();\n        if boot_test_pid_counts_complete(&child_pids) {";
    let cohort_close_before_quiesce = format!("{COHORT_CLOSE}{COHORT_QUIESCE}");
    let failed_close_before_execs = format!("{FAILED_CLOSE}    let mut closes = crate::ipc::fd::DeferredFdCloses::default();\n    let (plain, plain_kept,");
    let cohort_open_after_forks = format!("{COHORT_OPEN}{COHORT_QUIESCE}");
    const FAILED_DELTAS_END: &str = "        .saturating_sub(failed_leaves_before);\n";
    let failed_destructured_shadow = format!("{FAILED_DELTAS_END}    let (balance, _): (i64, ()) = (balance.min(0), ());\n");
    let failed_mut_shadow = format!("{FAILED_DELTAS_END}    let mut balance = balance;\n    balance = balance.min(0);\n");
    let failed_struct_shadow = format!("{FAILED_DELTAS_END}    struct Shadow {{ balance: i64 }}\n    let Shadow {{ balance }} = Shadow {{ balance: balance.min(0) }};\n");
    // Each weakening below, one or two replacements, turns the validator red.
    for steps in [
        vec![(PROVIDER, "let balance = failed_window.kept() as i64;", "let balance = 0i64;")],
        vec![(PROVIDER, "        return TestResult::Fail(\"a failed x86 exec's frame tally overflowed\");", "        let _ = 0;")],
        vec![(PROVIDER, "if failed_window.foreign_beyond_stacks() != 0 {", "if failed_window.foreign_beyond_stacks() > 1 {")],
        vec![(PROVIDER, "if failed_roots_retired != 2", "if failed_roots_retired > 2")],
        vec![(PROVIDER, "failed_window.reading.taken.iter().sum::<u64>() - failed_tally_kernel_stacks", "failed_window.reading.taken.iter().sum::<u64>()")],
        // The failed-exec window closed before the execs run: an empty window.
        vec![
            (PROVIDER, FAILED_CLOSE, ""),
            (PROVIDER, "    let mut closes = crate::ipc::fd::DeferredFdCloses::default();\n    let (plain, plain_kept,", &failed_close_before_execs),
        ],
        vec![(PROVIDER, "let allocator_balance = cohort_window.kept() as i64;", "let allocator_balance = cohort_window.used_delta - cohort_window.heap_delta;")],
        vec![(PROVIDER, "        return TestResult::Fail(\"exec cohort frame tally overflowed\");", "        let _ = 0;")],
        vec![(PROVIDER, "        return TestResult::Fail(\"exec cohort returned a frame it did not claim\");", "        let _ = 0;")],
        vec![(PROVIDER, "cohort_window.reading.taken.iter().sum::<u64>() - cohort_tally_kernel_stacks", "cohort_window.reading.taken.iter().sum::<u64>()")],
        // The cohort window closed before the quiesce loop retires the roots.
        vec![(PROVIDER, COHORT_CLOSE, ""), (PROVIDER, COHORT_QUIESCE, &cohort_close_before_quiesce)],
        // The cohort window opened after the forks.
        vec![(PROVIDER, COHORT_OPEN, ""), (PROVIDER, COHORT_QUIESCE, &cohort_open_after_forks)],
        // The global count read again beside the tally.
        vec![(PROVIDER, "    let allocator_balance = cohort_window.kept() as i64;\n", "    let allocator_balance = cohort_window.kept() as i64;\n    let allocator_balance = allocator_balance + frame_allocator_used_frames() as i64;\n")],
        // Review round 1: a typed shadow of either balance hides a leak.
        vec![(PROVIDER, "    let allocator_balance = cohort_window.kept() as i64;\n", "    let allocator_balance = cohort_window.kept() as i64;\n    let allocator_balance: i64 = allocator_balance.min(0);\n")],
        // Placed after the pinned failed-exec span, so only the binding count
        // can reject them.
        vec![(PROVIDER, FAILED_DELTAS_END, &failed_destructured_shadow)],
        vec![(PROVIDER, FAILED_DELTAS_END, &failed_mut_shadow)],
        // Review round 2: an attributed shadow and a struct-pattern shadow.
        vec![(PROVIDER, "    let allocator_balance = cohort_window.kept() as i64;\n", "    let allocator_balance = cohort_window.kept() as i64;\n    #[cfg(target_arch = \"x86_64\")]\n    let allocator_balance = allocator_balance.min(0);\n")],
        vec![(PROVIDER, FAILED_DELTAS_END, &failed_struct_shadow)],
        // A commented copy of the close ahead of the live one.
        vec![(PROVIDER, COHORT_CLOSE, "    /* let cohort_window = cohort_window.close(); */\n    let cohort_window = cohort_window.close();\n    cohort_window.print(\"EXEC_COHORT\");\n")],
    ] {
        let mut mutated: Vec<(String, String)> = sources.to_vec();
        for &(path, needle, replacement) in &steps {
            let original = source(&mutated, path).to_owned();
            assert!(original.contains(needle), "mutation needle missing in {path}: {needle}");
            mutated = with_replaced_source(&mutated, path, original.replacen(needle, replacement, 1));
        }
        assert!(
            validate_exec_cohort_tally(&mutated).is_err(),
            "validator stayed green with {steps:?}"
        );
    }
}

fn validate_process_page_table_runtime_oracle(sources: &[(String, String)]) -> Result<(), ()> {
    let process_memory = source(sources, "kernel/src/memory/process_memory.rs");
    let gate = function_body(process_memory, "page_table_custody_disposition_gate_test");
    let normalized_gate = normalized_code(gate);
    if !gate.contains("terminated.abandon(AbandonReason::AlreadyTerminated);")
        || !gate.contains("drop(undecided);")
        || !gate.contains("after_abandon[3] != start[3] + 1")
        || !gate.contains("after_drop[4] != after_abandon[4] + 1")
        || !gate.contains("for sentinel in sentinels")
        || !gate.contains("retiring.map_page(page, frame, flags)")
        || !gate.contains("let recorded = retiring.recorded_table_frames_for_gate();")
        || !gate.contains("if recorded != expected_recorded {")
        || !gate.contains("retiring.gate_sentinels(X86_CUSTODY_SENTINEL_COUNT)")
        || !gate.contains("retiring.gate_page_is_unmapped(page)")
        || !gate.contains("O3: sentinel address was already mapped")
        || !gate.contains("retiring.gate_inherited_slot_address()")
        || !gate.contains("O4: inherited root slot was not refused fail-closed")
        || !gate.contains("PT_ROOT_SLOT_REFUSED.aggregate() != refused_before + 1")
        || !gate.contains("retiring.release_mapped_leaves();")
        || !gate.contains("retiring.retire_bounded(u64::MAX - 3, &mut budget)")
        || !normalized_gate.contains("if after_retire[2] != after_drop[2] ||")
        || !gate.contains("PT_ROOTS_RETIRED.aggregate() != retired_before + 1")
        || !gate.contains("!= returned_before + recorded as u64 + 1")
        || !gate.contains("PT_RETIRE_FRAMES_LOST.aggregate() != lost_before")
        || !gate.contains("PT_RETIRE_BUDGET_REQUEUED.aggregate() != requeued_before")
        // The aarch64 F4 derives its tables from the fixture's page and the clock page's path; x86 intentionally computes recorded custody plus its root.
        || !gate.contains("x86_corrupt_executable_fixture()")
        || !gate.contains("[EXEC_FAILED_RELEASE_ORACLE:x86:")
        || !gate.contains("drop(unpublished);")
        || !gate.contains("F4/x86: corrupt executable did not fail after its first mapping")
        || !gate.contains("F4/x86: corrupt executable failed before it mapped a leaf")
        || !gate.contains("!= tables_returned_before + recorded_pre + 1")
        || !gate.contains("F4/x86: failed exec did not release unpublished custody exactly")
        // The x86 table-frame expectation stays computed from recorded custody; a hard-coded hierarchy cost is a regression.
        || gate.contains("recorded_pre + 4")
        || gate.contains("recorded_pre = 3")
        || gate.contains("no_arch.abandon(AbandonReason::NoArchPipeline);")
        || gate.contains("after_no_arch[2] != after_drop[2] + 1")
        || !gate.contains("PT_TABLE_FRAMES_RETURNED.aggregate()")
        || gate.matches("free_list_len_for_gate()").count() != 8
        || gate.contains("&& false")
        || gate.contains("|| true")
    {
        return Err(());
    }

    let registry = source(sources, "kernel/src/test_framework/registry.rs");
    let registry_mask = code_mask(registry);
    let registrations = identifier_offsets(
        registry,
        &registry_mask,
        "page_table_custody_disposition_gate_test",
    );
    if registrations.len() != 1 || registry.contains("page_table_custody_disposition_gate_test as")
    {
        return Err(());
    }
    let test_def = enclosing_test_def(registry, &registry_mask, registrations[0]).ok_or(())?;
    if !test_def.contains("name: \"page_table_custody_disposition_gate\"")
        || !test_def.contains("arch: Arch::Aarch64")
        || !test_def.contains("stage: TestStage::SerialBoot")
    {
        return Err(());
    }
    let detach_registrations =
        identifier_offsets(registry, &registry_mask, "exec_detach_oracle_test");
    if detach_registrations.len() != 1 || registry.contains("exec_detach_oracle_test as") {
        return Err(());
    }
    let detach_test_def =
        enclosing_test_def(registry, &registry_mask, detach_registrations[0]).ok_or(())?;
    if !detach_test_def.contains("name: \"exec_detach_oracle\"")
        || !detach_test_def.contains("arch: Arch::Aarch64")
        || !detach_test_def.contains("stage: TestStage::PostScheduler")
    {
        return Err(());
    }
    let clone_registrations =
        identifier_offsets(registry, &registry_mask, "clone_admission_oracle_test");
    if clone_registrations.len() != 1 || registry.contains("clone_admission_oracle_test as") {
        return Err(());
    }
    let clone_test_def =
        enclosing_test_def(registry, &registry_mask, clone_registrations[0]).ok_or(())?;
    if !clone_test_def.contains("name: \"clone_admission_oracle\"")
        || !clone_test_def.contains("arch: Arch::Aarch64")
        || !clone_test_def.contains("stage: TestStage::PostScheduler")
    {
        return Err(());
    }

    let memory = source(sources, "kernel/src/memory/mod.rs");
    if code_offsets(
        memory,
        &code_mask(memory),
        "process_memory::run_x86_page_table_custody_gate();",
    )
    .len()
        != 1
    {
        return Err(());
    }

    let main = source(sources, "kernel/src/main.rs");
    if code_offsets(
        main,
        &code_mask(main),
        "teardown::run_x86_retire_cohort_gate();",
    )
    .len()
        != 1
    {
        return Err(());
    }
    if code_offsets(
        main,
        &code_mask(main),
        "teardown::run_x86_exec_cohort_gate();",
    )
    .len()
        != 1
    {
        return Err(());
    }
    if code_offsets(
        main,
        &code_mask(main),
        "teardown::run_x86_exec_detach_gate();",
    )
    .len()
        != 1
    {
        return Err(());
    }
    if code_offsets(
        main,
        &code_mask(main),
        "teardown::run_x86_clone_admission_gate();",
    )
    .len()
        != 1
    {
        return Err(());
    }
    let teardown = source(sources, "kernel/src/tracing/providers/teardown.rs");
    let retire_cohort_wrapper = function_body(teardown, "run_x86_retire_cohort_gate");
    let wrapper_mask = code_mask(retire_cohort_wrapper);
    if call_offsets(
        retire_cohort_wrapper,
        &wrapper_mask,
        "fork_exit_defer_reclaim_pairing_test",
    )
    .len()
        != 1
        || !retire_cohort_wrapper.contains("assert!(result.is_pass()")
        || retire_cohort_wrapper.contains("x86_retire_cohort:PASS")
    {
        return Err(());
    }
    let exec_cohort_wrapper = function_body(teardown, "run_x86_exec_cohort_gate");
    let exec_wrapper_mask = code_mask(exec_cohort_wrapper);
    if call_offsets(
        exec_cohort_wrapper,
        &exec_wrapper_mask,
        "exec_supersede_cohort_test",
    )
    .len()
        != 1
        || !exec_cohort_wrapper.contains("assert!(result.is_pass()")
        || exec_cohort_wrapper.contains("x86_exec_cohort:PASS")
    {
        return Err(());
    }
    let exec_detach_wrapper = function_body(teardown, "run_x86_exec_detach_gate");
    let detach_wrapper_mask = code_mask(exec_detach_wrapper);
    if call_offsets(
        exec_detach_wrapper,
        &detach_wrapper_mask,
        "exec_detach_oracle_test",
    )
    .len()
        != 1
        || !exec_detach_wrapper.contains("assert!(result.is_pass()")
        || exec_detach_wrapper.contains("exec_detach_oracle:PASS")
    {
        return Err(());
    }
    let clone_wrapper = function_body(teardown, "run_x86_clone_admission_gate");
    let clone_wrapper_mask = code_mask(clone_wrapper);
    if call_offsets(
        clone_wrapper,
        &clone_wrapper_mask,
        "clone_admission_oracle_test",
    )
    .len()
        != 1
        || !clone_wrapper.contains("assert!(result.is_pass()")
        || clone_wrapper.contains("clone_admission_oracle:PASS")
    {
        return Err(());
    }
    let harness = repo_text("docker/qemu/run-x86-boot-tests.sh");
    (harness.contains("page_table_custody_disposition_gate:PASS")
        && harness.contains("x86_retire_cohort:PASS")
        && harness.contains("x86_exec_cohort:PASS")
        && harness.contains("exec_detach_oracle:PASS")
        && harness.contains("clone_admission_oracle:PASS")
        && harness.contains("[PT_CUSTODY_COUNTERS:x86:recorded=14:no_proof=0:no_arch=0:terminated=1:undecided=1:retired=2:returned=14:lost=0:requeued=0]")
        && harness.contains("[PT_RETIRE_COHORT:x86:children=64:retired=65:returned=837:recorded=772:lost=0:no_arch=0:undecided=0:mid_retire=0:kstack_returns=64:balance=0]")
        && harness.contains("[PT_EXEC_COHORT:x86:children=16:superseded=3:roots=64:returned=832:recorded=768:lost=0:leaf_recorded=256:leaf_released=256:leaf_returned=192:custody_refused=0:decref_unregistered=0:undecided=0:mid_retire=0:no_arch=0:balance=0]")
        && harness.contains("[EXEC_DETACH_ORACLE:x86:bodies=2:fail_preserved=2:group_waited=2:took_over=2:fresh_root=2:sharer_kept=2:custody_balance=0:leaf_residual=0:stack_residual=0:kstack_frames_released=128:old_group_reached_pre=2:group_reached_post=2:member_id_unused_post=2]")
        && harness.contains("[CLONE_ADMISSION_ORACLE:x86:admitted=1:refused=2:creating_refused=1:published_admitted=2:balance=0]")
        && harness
            .matches("page_table_custody_disposition_gate:PASS")
            .count()
            == 2
        && harness.matches("x86_retire_cohort:PASS").count() == 2
        && harness.matches("x86_exec_cohort:PASS").count() == 2
        && harness.matches("exec_detach_oracle:PASS").count() == 2
        && harness.matches("clone_admission_oracle:PASS").count() == 2
        && harness.matches("PT_CUSTODY_COUNTERS:x86:").count() == 1
        && harness.matches("PT_RETIRE_COHORT:x86:").count() == 1
        && harness.matches("PT_EXEC_COHORT:x86:").count() == 1
        && harness.matches("EXEC_DETACH_ORACLE:x86:").count() == 1
        && harness.matches("CLONE_ADMISSION_ORACLE:x86:").count() == 1
        && harness.contains("grep -h -c 'Refusing to map'"))
        .then_some(())
        .ok_or(())
}

#[test]
fn process_page_table_custody_ratchets_are_exact() {
    let sources = rust_sources_below("kernel/src");
    let mut failures = Vec::new();
    record(
        &mut failures,
        "R2 process mapper recorder was bypassed",
        validate_process_table_recorder(&sources),
    );
    record_unit(
        &mut failures,
        "R4 ProcessPageTable Drop gained a freeing path",
        validate_process_page_table_drop_is_non_freeing(&sources),
    );
    record(
        &mut failures,
        "R3 process page-table retirement escaped the proof-gated site",
        validate_process_page_table_retire_site(&sources),
    );
    record(
        &mut failures,
        "R5 process page-table disposition set changed",
        validate_process_page_table_dispositions(&sources),
    );
    record_unit(
        &mut failures,
        "R6 process page-table counter inventory changed",
        validate_process_page_table_counter_inventory(&sources),
    );
    record_unit(
        &mut failures,
        "R7 process page-table exit path gained log/format/heap work",
        validate_process_page_table_exit_paths_are_minimal(&sources),
    );
    record_unit(
        &mut failures,
        "PR-2 virtual-page leaf custody or fail-closed release changed",
        validate_leaf_custody(&sources),
    );
    record_unit(
        &mut failures,
        "PR-3 root-slot custody guard changed",
        validate_root_slot_custody(&sources),
    );
    record_unit(
        &mut failures,
        "O2/G-H process page-table runtime oracle became vacuous",
        validate_process_page_table_runtime_oracle(&sources),
    );
    record_unit(
        &mut failures,
        "PR-1c leak or per-PID retirement oracle became vacuous",
        validate_pr1c_retirement_oracles(&sources),
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn live_table_reclaim_unlinks_and_invalidates_before_returning_lease() {
    let planner = repo_text("kernel/src/memory/table_reclaim.rs");
    let walk = function_body(&planner, "walk");
    let unlink = walk.find("let frame = self.ops.unlink(table, index);").unwrap();
    let invalidate = walk.find("self.ops.flush();").unwrap();
    let release = walk.find("self.ops.release(frame);").unwrap();
    assert!(unlink < invalidate && invalidate < release);

    let process_memory = repo_text("kernel/src/memory/process_memory.rs");
    let adapter = &process_memory[process_memory
        .find("impl crate::memory::table_reclaim::TableOps for ReclaimTables<'_>")
        .unwrap()..];
    let unlink = function_body(adapter, "unlink");
    let clear = unlink.find("[index].store(0, Ordering::Release);").unwrap();
    let custody = unlink.find("self.0.tables.leases.swap_remove(lease_index)").unwrap();
    assert!(clear < custody);
    assert!(!unlink.contains("return_lease("));
    let flush = function_body(adapter, "flush");
    assert!(flush.contains(
        "crate::memory::tlb::flush_user_tables(self.0.level_4_frame.start_address().as_u64());"
    ));
    assert!(!flush.contains("return_lease("));
    let release = function_body(adapter, "release");
    assert_eq!(release.matches("return_lease(frame)").count(), 1);
}

#[test]
fn frame_ledger_return_and_initialization_ratchets_are_exact() {
    let sources = rust_sources_below("kernel/src");
    let mut failures = Vec::new();
    record_unit(
        &mut failures,
        "R7 frame-ledger hot path gained log/format/heap work",
        validate_frame_ledger_hot_paths(&sources),
    );
    record_unit(
        &mut failures,
        "frame ledger regained eager or post-publication allocation",
        validate_frame_ledger_bounded_boot_allocation(&sources),
    );
    record(
        &mut failures,
        "R1 frame-return choke point changed",
        validate_frame_return_choke_point(&sources),
    );
    record_unit(
        &mut failures,
        "R9 ARM/x86 frame-ledger boot order changed",
        validate_frame_ledger_boot_order(&sources),
    );
    record(
        &mut failures,
        "R9 frame-ledger initialization moved",
        validate_frame_ledger_init(&sources),
    );
    record_unit(
        &mut failures,
        "frame-custody runtime oracle became vacuous",
        validate_frame_ledger_runtime_oracles(&sources),
    );
    record_unit(
        &mut failures,
        "boot-test oracle gained an always-true/always-false vacuity shape",
        validate_no_vacuous_test_conditions(&sources),
    );
    record_unit(
        &mut failures,
        "x86 frame-custody harness became vacuous",
        validate_x86_frame_custody_harness(&repo_text("docker/qemu/run-x86-boot-tests.sh")),
    );
    record_unit(
        &mut failures,
        "workqueue probe lost its progress key or regained a timing-based wait",
        validate_workqueue_progress_wait(source(
            &sources,
            "kernel/src/test_framework/registry.rs",
        )),
    );

    let provider = source(&sources, "kernel/src/tracing/providers/teardown.rs");
    record_unit(
        &mut failures,
        "frame-ledger counter inventory changed",
        validate_frame_ledger_counter_inventory(provider),
    );
    for counter in [
        "FRAME_RETURN_REFUSED_DOUBLE",
        "FRAME_RETURN_REFUSED_STALE",
        "FRAME_RETURN_REFUSED_NEVER_ALLOCATED",
        "FRAME_RETURN_REFUSED_UNTRACKED",
        "FRAME_DUPLICATE_ALLOC_REFUSED",
        "FRAME_RETURN_REFUSED_LIVE_LEAF",
    ] {
        check(
            &mut failures,
            &format!("counter declaration changed: {counter}"),
            provider.matches(&format!("counter!({counter},")).count()
                + provider
                    .matches(&format!("counter!(\n    {counter},"))
                    .count()
                == 1,
        );
        match provider.find(counter) {
            Some(declaration) => {
                let prefix = &provider[declaration.saturating_sub(80)..declaration];
                check(
                    &mut failures,
                    &format!("counter became conditional: {counter}"),
                    !prefix.contains("#[cfg("),
                );
            }
            None => failures.push(format!("missing counter {counter}")),
        }
    }
    // P6a PR-2 re-pin, derived per delta: 83 + TOMBSTONE_RESIDENT (the gauge)
    // + TOMBSTONE_REMOVED (the removal counter) + RECLAIM_ABANDONED_UNQUEUED
    // (binding condition C2 path (c), which requires `abandon_unqueued_reclaim`
    // to gain a counter in this PR) = 86. The two TOMBSTONE_JOIN counters were
    // already declared in PR-1 and are not part of this delta.
    // #653 adds RECLAIM_PASS_SELECTION_CAPPED, the production drain's
    // selection-cap counter, for 87. G35 adds PT_RECLAIM_NONEMPTY, for 88.
    // E1-3 removes FRAME_LOST_CONTENDED with LostContended, for 87.
    // DEV-320 adds the four EXIT_RETIRE_* counters of exit-time retirement, for 91.
    check(
        &mut failures,
        "COUNTER_COUNT is no longer 91",
        provider.contains("pub const COUNTER_COUNT: usize = 91;"),
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// E1-3: each frame-metadata ratchet rejects a deliberately broken variant of
/// the structure it pins.
#[test]
fn frame_metadata_ratchets_reject_broken_variants() {
    const ALLOCATOR: &str = "kernel/src/memory/frame_allocator.rs";
    const FIXTURE: &str = "kernel/src/memory/frame_allocator_tests.rs";
    const METADATA: &str = "kernel/src/memory/frame_meta.rs";
    let sources = rust_sources_below("kernel/src");
    assert!(validate_frame_return_choke_point(&sources).is_ok());
    assert!(validate_frame_ledger_hot_paths(&sources).is_ok());
    assert!(validate_frame_ledger_bounded_boot_allocation(&sources).is_ok());
    assert!(validate_frame_ledger_init(&sources).is_ok());
    assert!(validate_frame_ledger_runtime_oracles(&sources).is_ok());
    let broken = |path: &str, anchor: &str, replacement: &str| {
        let original = source(&sources, path);
        assert!(original.contains(anchor), "mutation anchor moved in {path}: {anchor}");
        with_replaced_source(&sources, path, original.replacen(anchor, replacement, 1))
    };

    // R1 (E1-8): the zones' and page caches' lists are reached only through
    // their lock helpers, a frame reaches a list in the allocator only from
    // return_lease's page_cache_cpu::free or the pinned never-claimed and
    // whole-block paths, and the fixtures name neither lock.
    for (path, anchor, replacement) in [
        (ALLOCATOR, "pub fn memory_stats() -> MemoryStats {",
            "fn rogue_free(pfn: u64) { if let Some(meta) = frame_meta() { page_cache_cpu::free(meta, &KernelZones, &KernelCaches, None, pfn, true); } }\n\npub fn memory_stats() -> MemoryStats {"),
        (ALLOCATOR, "pub fn memory_stats() -> MemoryStats {",
            "fn rogue_push(frame: u64) { if let Some(meta) = frame_meta() { ZONE_LOCKS[0].lock().free(meta, frame, 0); } }\n\npub fn memory_stats() -> MemoryStats {"),
        (ALLOCATOR, "ZONE_LOCKS[id].try_lock()?", "ZONE_LOCKS[id].lock()"),
        (ALLOCATOR, "        Err(outcome) => {\n            LEAKED_FRAMES.fetch_add(1, Ordering::Relaxed);",
            "        Err(outcome) => {\n            KernelZones.with(DMA32, true, |z| z.free(meta, 0, 0));\n            LEAKED_FRAMES.fetch_add(1, Ordering::Relaxed);"),
        (ALLOCATOR, "z.free_range(meta, base + index + 1, base + count)", "z.free_range(meta, base, base + count)"),
        (ALLOCATOR, "match meta.return_block(lease) {", "match meta.transition_block(meta.check_block(lease).unwrap()) {"),
        (FIXTURE, "pub fn free_list_len_for_gate() -> usize {",
            "fn rogue_fixture() -> bool { PCP_SLOTS.load(Ordering::Relaxed).is_null() }\n\npub fn free_list_len_for_gate() -> usize {"),
    ] {
        let variant = broken(path, anchor, replacement);
        assert!(validate_frame_return_choke_point(&variant).is_err(), "R1 accepted: {replacement}");
    }

    // R7: no logging, formatting or heap work on the lease paths, in the
    // allocator glue or anywhere in the metadata, buddy, zone and page-cache
    // modules; and a frame is freed only after its Returned transition.
    for (path, anchor, replacement) in [
        (ALLOCATOR, "pub(crate) fn return_lease(lease: FrameLease) -> ReturnOutcome {",
            "pub(crate) fn return_lease(lease: FrameLease) -> ReturnOutcome { log::info!(\"return\");"),
        (ALLOCATOR, "fn counted(outcome: ReturnOutcome) -> ReturnOutcome {",
            "fn note() { log::warn!(\"refused\"); }\n\nfn counted(outcome: ReturnOutcome) -> ReturnOutcome { note();"),
        (ALLOCATOR, "pub(crate) fn return_lease(lease: FrameLease) -> ReturnOutcome {",
            "pub(crate) fn return_lease(lease: FrameLease) -> ReturnOutcome { let _spare: alloc::vec::Vec<u64> = alloc::vec::Vec::with_capacity(1);"),
        (ALLOCATOR, "    if outcome == ReturnOutcome::Returned {\n        let wait = frame_ctx() != Ctx::Atomic;",
            "    if true {\n        let wait = frame_ctx() != Ctx::Atomic;"),
        (METADATA, "    pub fn entry(&self, pfn: u64) -> Option<&FrameMeta> {",
            "    pub fn entry(&self, pfn: u64) -> Option<&FrameMeta> {\n        log::trace!(\"entry {}\", pfn);"),
        ("kernel/src/memory/buddy.rs", "pub struct Buddy {", "pub struct Spill(alloc::boxed::Box<[u64]>);\n\npub struct Buddy {"),
        ("kernel/src/memory/page_cache_cpu.rs", "pub struct PageCache {", "pub struct Spill(Vec<u64>);\n\npub struct PageCache {"),
    ] {
        let variant = broken(path, anchor, replacement);
        assert!(validate_frame_ledger_hot_paths(&variant).is_err(), "R7 accepted: {replacement}");
    }

    // The metadata is carved and built before the ranges are published.
    for (path, anchor, replacement) in [
        (ALLOCATOR, "    FRAME_META.call_once(|| meta);\n    MEMORY_INFO.call_once(|| ranges);",
            "    MEMORY_INFO.call_once(|| ranges);\n    FRAME_META.call_once(|| meta);"),
        ("kernel/src/platform_config.rs",
            "let metadata = crate::memory::frame_meta::build(&mut ranges, &LiveBootMemory);",
            "let metadata = Ok(crate::memory::frame_meta::FrameMetaMap::empty());"),
        (METADATA, "    stats.spare_pages = pool.count;",
            "    let _late = set.carve(PAGE_SIZE, PAGE_SIZE, u64::MAX);\n    stats.spare_pages = pool.count;"),
    ] {
        let variant = broken(path, anchor, replacement);
        assert!(validate_frame_ledger_bounded_boot_allocation(&variant).is_err(), "boot carve accepted: {replacement}");
    }

    // R9: the metadata precedes the heap, kernel page tables and process roots.
    for (path, anchor, replacement) in [
        ("kernel/src/memory/mod.rs", "    frame_allocator::init(memory_regions);",
            "    let _p = process_memory::ProcessPageTable::new();\n    frame_allocator::init(memory_regions);"),
        ("kernel/src/main_aarch64.rs",
            "    kernel::memory::frame_allocator::init_aarch64(&frame_pool.ranges, frame_metadata);\n    kernel::memory::init_aarch64_heap();",
            "    kernel::memory::init_aarch64_heap();\n    kernel::memory::frame_allocator::init_aarch64(&frame_pool.ranges, frame_metadata);"),
        ("kernel/src/main_aarch64.rs",
            "    kernel::memory::frame_allocator::init_aarch64(&frame_pool.ranges, frame_metadata);",
            "    let _p = kernel::memory::process_memory::ProcessPageTable::new();\n    kernel::memory::frame_allocator::init_aarch64(&frame_pool.ranges, frame_metadata);"),
    ] {
        let variant = broken(path, anchor, replacement);
        assert!(validate_frame_ledger_init(&variant).is_err(), "R9 accepted: {replacement}");
    }

    // The O2 refusal gate and the lease rules stay mutation-sensitive.
    for (path, anchor, replacement) in [
        (METADATA, "if observed >> 2 != generation {", "if observed >> 2 != generation && false {"),
        (METADATA, "ST_FREE => return Err(ReturnOutcome::RefusedDoubleRelease),", "ST_FREE => {}"),
        (METADATA, "Ok(step) => self.free_finish(step),", "Ok(_) => ReturnOutcome::Returned,"),
        (METADATA, "!= ST_UNTRACKED).then_some(meta)", "!= 4).then_some(meta)"),
        (ALLOCATOR, "ReturnOutcome::RefusedStale => teardown::FRAME_RETURN_REFUSED_STALE.increment(),",
            "ReturnOutcome::RefusedStale => {}"),
        (FIXTURE, "let generation = frame_meta()?.claim(pfn(stale.frame), 0, 0).ok()?;",
            "let generation = stale.generation + 1;"),
        (FIXTURE, "        || !listed_free(lease.frame)\n", ""),
        (FIXTURE, "deallocate_frame(untracked);",
            "let _ = return_lease(FrameLease { frame: untracked, generation: 0 });"),
        (FIXTURE, "if start != [0; 5] {", "if start != [0; 5] && start[0] == u64::MAX {"),
        (FIXTURE, "let Some(replacement) = allocate_past_live_candidates(&frames) else {",
            "let Some(replacement) = Some(allocate_frame_leased()) else {"),
        (FIXTURE, "    let still_listed = frames.iter().any(|&frame| frame_entry(frame).is_some_and(|entry| entry.flags() & PCP_CACHED != 0));\n",
            "    let still_listed = false;\n"),
        (FIXTURE, "        || end[4] != start[4] + 3\n    {", "        || end[4] < start[4]\n    {"),
        (FIXTURE, "if counters() != [1, 1, 1, 1, 3] {", "if counters() == [0; 5] {"),
    ] {
        let variant = broken(path, anchor, replacement);
        assert!(validate_frame_ledger_runtime_oracles(&variant).is_err(), "O2 accepted: {replacement}");
    }

}

#[test]
fn current_teardown_bypass_surface_is_exact() {
    let sources = rust_sources_below("kernel/src");
    let mut failures = Vec::new();

    // This ratchet catches a future futex implementation that separates the user-word
    // comparison from enqueue/publication, reopening the check-to-sleep lost-wake window.
    record(
        &mut failures,
        "futex wait check/enqueue atomicity",
        validate_futex_wait_atomicity(&sources),
    );

    // This ratchet catches a second unsynchronised waiter container replacing the scheduler-
    // integrated queue head, which would let wake and teardown paths disagree about ownership.
    record(
        &mut failures,
        "futex queue value type",
        validate_futex_queue_value_type(&sources),
    );

    // This ratchet catches any newly discovered sleeping syscall that schedules while the
    // syscall-entry preempt count remains elevated, which can starve timer-driven wakeups.
    let mut sleeping_sources = rust_sources_below("kernel/src/syscall").clone();
    sleeping_sources.push((
        "kernel/src/task/waitqueue.rs".to_owned(),
        source(&sources, "kernel/src/task/waitqueue.rs").to_owned(),
    ));
    sleeping_sources.sort_by(|left, right| left.0.cmp(&right.0));
    record(
        &mut failures,
        "sleeping syscall preempt discipline",
        validate_sleeping_preempt_discipline(&sleeping_sources),
    );

    // This ratchet catches reacquiring the process-manager lock after group-key lookup and
    // before the futex map lock, preserving the documented manager -> map lock ordering.
    record(
        &mut failures,
        "futex map lock order",
        validate_futex_lock_order(&sources),
    );

    // This ratchet catches diagnostic output re-entering the logger on the wait/wake path,
    // where formatting or logger locks can perturb the synchronization being measured.
    record(
        &mut failures,
        "futex wait/wake logging discipline",
        validate_futex_wait_wake_logging(&sources),
    );

    // This ratchet catches the oracle driver losing its arming handshake or wait bounds,
    // which let a production image block init on boot_tests-only plumbing, and catches the
    // negative-control gate losing the profile or markers that make it a control at all.
    record(
        &mut failures,
        "futex oracle driver self-limiting and production-profile gate",
        validate_futex_driver_self_limiting_and_prod_gate(
            &repo_text("userspace/programs/src/futex_handoff_oracle.rs"),
            &repo_text("docker/qemu/run-aarch64-prod-profile-boot-test.sh"),
            &sources,
        ),
    );

    // This ratchet catches a kernel oracle marker or gate grep being removed, which would let
    // a boot gate pass without proving that the load-bearing futex self-check actually ran.
    record(
        &mut failures,
        "futex oracle marker and gate pins",
        validate_futex_oracle_marker_and_gate_pins(&sources),
    );

    // This ratchet catches record_arm reverting to a fresh internal clock read for its
    // stored ARM_NS anchor instead of the base_ns futex.rs already computed the deadline
    // from -- the #627 regression that understated stage3's measured elapsed time.
    record(
        &mut failures,
        "futex oracle record_arm base_ns anchor",
        validate_futex_oracle_record_arm_anchor(&sources),
    );

    record(
        &mut failures,
        "per-architecture clear_child_tid exit handling",
        validate_clear_child_tid_exit_paths(&sources),
    );

    record(
        &mut failures,
        "Process::terminate callers",
        validate_census(
            &census(&sources, |source, mask| {
                method_call_offsets(source, mask, "terminate")
            }),
            TERMINATE_CALLS,
        ),
    );
    record(
        &mut failures,
        "Process::terminate_minimal callers",
        validate_census(
            &census(&sources, |source, mask| {
                method_call_offsets(source, mask, "terminate_minimal")
            }),
            TERMINATE_MINIMAL_CALLS,
        ),
    );

    let init_sites = census(&sources, |source, mask| {
        code_offsets(source, mask, "ProcessId::new(1)")
    });
    let test_sites: Census = init_sites
        .iter()
        .filter(|((path, _), _)| path == "kernel/src/test_userspace.rs")
        .map(|(anchor, count)| (anchor.clone(), *count))
        .collect();
    let production_sites: Census = init_sites
        .iter()
        .filter(|((path, _), _)| path != "kernel/src/test_userspace.rs")
        .map(|(anchor, count)| (anchor.clone(), *count))
        .collect();
    record(
        &mut failures,
        "production PID-1 literals",
        validate_census(&production_sites, PRODUCTION_INIT_PID_SITES),
    );
    record(
        &mut failures,
        "test_minimal_userspace PID-1 allowlist",
        validate_census(&test_sites, TEST_INIT_PID_SITES),
    );
    let test_userspace = source(&sources, "kernel/src/test_userspace.rs");
    let test_minimal_count = test_userspace
        .matches("pub fn test_minimal_userspace()")
        .count();
    check(
        &mut failures,
        "test_minimal_userspace must remain uniquely nameable",
        test_minimal_count == 1,
    );
    if test_minimal_count == 1 {
        check(
            &mut failures,
            "the three test PID-1 sites must remain in test_minimal_userspace",
            function_body(test_userspace, "test_minimal_userspace")
                .matches("ProcessId::new(1)")
                .count()
                == 3,
        );
    }

    record(
        &mut failures,
        "terminate_process_threads callers",
        validate_census(
            &census(&sources, |source, mask| {
                method_call_offsets(source, mask, "terminate_process_threads")
            }),
            QUARANTINE_CALLS,
        ),
    );
    record(
        &mut failures,
        "kernel_stack_allocation ownership mutations",
        validate_census(
            &census(&sources, |source, mask| {
                code_offsets(source, mask, ".kernel_stack_allocation =")
            }),
            KERNEL_STACK_MUTATIONS,
        ),
    );
    record(
        &mut failures,
        "enqueue_process_reclaim caller ratchet changed",
        validate_reclaim_enqueue_callers(&sources),
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn init_pid_reservation_is_single_sourced() {
    let sources = rust_sources_below("kernel/src");
    let next_pid_allocations = census(&sources, |source, mask| {
        identifier_offsets(source, mask, "next_pid")
            .into_iter()
            .filter(|offset| {
                code_follows(
                    source,
                    mask,
                    offset + "next_pid".len(),
                    ".fetch_add(",
                )
            })
            .collect()
    });
    if let Err(diff) = validate_census(&next_pid_allocations, NEXT_PID_FETCH_ADD_SITES) {
        panic!("next_pid.fetch_add census changed\n{}", diff.join("\n"));
    }

    let allocation_calls = census(&sources, |source, mask| {
        call_offsets(source, mask, "allocate_ordinary_pid")
    });
    if let Err(diff) = validate_census(&allocation_calls, ALLOCATE_ORDINARY_PID_CALLS) {
        panic!(
            "allocate_ordinary_pid call-site census changed\n{}",
            diff.join("\n")
        );
    }

    let manager = source(&sources, "kernel/src/process/manager.rs");
    let new_body = function_body(manager, "new");
    let new_mask = code_mask(new_body);
    assert_eq!(
        code_offsets(
            new_body,
            &new_mask,
            "AtomicU64::new(FIRST_ORDINARY_PID)"
        )
        .len(),
        1,
        "ProcessManager::new must initialize next_pid from FIRST_ORDINARY_PID"
    );
    assert!(
        code_offsets(new_body, &new_mask, "AtomicU64::new(1)").is_empty(),
        "ProcessManager::new regained a numeric init-PID initializer"
    );

    for name in ["RESERVED_INIT_PID", "FIRST_ORDINARY_PID"] {
        let definitions = census(&sources, |source, mask| {
            typed_u64_constant_definition_offsets(source, mask, name)
        });
        if let Err(diff) = validate_census(&definitions, INIT_PID_CONSTANT_DEFINITION) {
            panic!("{name} definition census changed\n{}", diff.join("\n"));
        }
    }
}

#[test]
fn hardcoded_init_pid_shapes_are_confined_to_the_reservation() {
    let sources = rust_sources_below("kernel/src");
    if let Err(diff) = validate_hardcoded_init_pid_constants(&sources) {
        panic!("hardcoded init-PID constant family changed\n{}", diff.join("\n"));
    }
    if let Err(diff) = validate_direct_init_pid_comparisons(&sources) {
        panic!("direct init-PID comparison family changed\n{}", diff.join("\n"));
    }

    let extra_constant = with_synthetic_source(
        &sources,
        "kernel/src/synthetic_init_pid_constant.rs",
        "const INIT_PID: u64 = 1;",
    );
    assert!(validate_hardcoded_init_pid_constants(&extra_constant).is_err());

    let extra_comparison = with_synthetic_source(
        &sources,
        "kernel/src/synthetic_init_pid_comparison.rs",
        "fn rogue(process: &Process) { if process.id.as_u64() == 1 {} }",
    );
    assert!(validate_direct_init_pid_comparisons(&extra_comparison).is_err());
}

#[test]
fn init_designation_authority_is_closed() {
    let sources = rust_sources_below("kernel/src");
    if let Err(failures) = validate_init_designation_authority(&sources) {
        panic!("{}", failures.join("\n"));
    }

    let forged_ticket = with_synthetic_source(
        &sources,
        "kernel/src/synthetic_init_designation_ticket.rs",
        "fn forge(pid: ProcessId, main_thread: Box<Thread>) { let _ = InitDesignationTicket { provisional_pid: pid, main_thread }; }",
    );
    assert!(validate_init_designation_authority(&forged_ticket).is_err());

    let manager = source(&sources, "kernel/src/process/manager.rs");
    let extra_writer = manager.replacen(
        "        self.create_init_process_at(",
        "        self.designated_init = Some(pid);\n        self.create_init_process_at(",
        1,
    );
    assert_ne!(extra_writer, manager, "create_init_process injection anchor");
    let extra_writer = with_replaced_source(
        &sources,
        "kernel/src/process/manager.rs",
        extra_writer,
    );
    assert!(validate_init_designation_authority(&extra_writer).is_err());
}

#[test]
fn process_row_map_mutations_are_authority_scoped() {
    let sources = rust_sources_below("kernel/src");
    let mut failures = Vec::new();
    record(
        &mut failures,
        "process-row map mutation census changed",
        validate_census(
            &process_row_map_mutation_census(&sources),
            PROCESS_ROW_MAP_MUTATIONS,
        ),
    );

    let manager = source(&sources, "kernel/src/process/manager.rs");
    check(
        &mut failures,
        "ProcessManager::processes is no longer a private field",
        process_row_map_field_is_private(manager),
    );
    let mutable_borrows = census(&sources, mutable_process_row_map_borrow_offsets);
    record(
        &mut failures,
        "the process-row map gained a mutable alias",
        validate_census(&mutable_borrows, &[]),
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));

    let raw_removal = manager.replacen(
        "        drop(self.remove_process(provisional_pid));",
        "        self.processes.remove(&provisional_pid);",
        1,
    );
    assert_ne!(raw_removal, manager, "F1 raw-removal injection anchor");
    let raw_removal = with_replaced_source(&sources, "kernel/src/process/manager.rs", raw_removal);
    let raw_removal_failures = validate_census(
        &process_row_map_mutation_census(&raw_removal),
        PROCESS_ROW_MAP_MUTATIONS,
    )
    .expect_err("F1 raw removal escaped the process-row census");
    eprintln!(
        "F1 raw-removal mutation:\n{}",
        raw_removal_failures.join("\n")
    );
    assert_eq!(
        raw_removal_failures,
        ["+ kernel/src/process/manager.rs :: impl ProcessManager::fn hold_init_publication => remove  (1 occurrences, expected none)"]
    );

    let retained = manager.replacen(
        "    pub fn remove_process(&mut self, pid: ProcessId) -> Option<Process> {",
        "    pub fn remove_process(&mut self, pid: ProcessId) -> Option<Process> {\n        self.processes.retain(|_, _| true);",
        1,
    );
    assert_ne!(retained, manager, "process-row retain injection anchor");
    let retained = with_replaced_source(&sources, "kernel/src/process/manager.rs", retained);
    let retained_failures = validate_census(
        &process_row_map_mutation_census(&retained),
        PROCESS_ROW_MAP_MUTATIONS,
    )
    .expect_err("differently-shaped row mutation escaped the process-row census");
    eprintln!(
        "F1 differently-shaped mutation:\n{}",
        retained_failures.join("\n")
    );
    assert_eq!(
        retained_failures,
        ["+ kernel/src/process/manager.rs :: impl ProcessManager::fn remove_process => retain  (1 occurrences, expected none)"]
    );
}

#[test]
fn keyed_row_lookups_go_through_the_tombstone_predicates() {
    let sources = rust_sources_below("kernel/src");
    let mut failures = Vec::new();
    record(
        &mut failures,
        "raw keyed process-row lookup census changed",
        validate_census(&raw_keyed_row_lookup_census(&sources), RAW_KEYED_ROW_LOOKUPS),
    );
    record(
        &mut failures,
        "tombstone-visible row lookup census changed",
        validate_census(
            &tombstone_visible_row_lookup_census(&sources),
            TOMBSTONE_VISIBLE_ROW_LOOKUPS,
        ),
    );
    let manager = source(&sources, "kernel/src/process/manager.rs");
    check(
        &mut failures,
        "the tombstone-blind predicate stopped filtering tombstones",
        predicate_body(manager, "live_row") == Some("{self.get(pid).filter(|row|!row.is_tombstone())}".to_owned())
            && predicate_body(manager, "live_row_mut")
                == Some("{self.get_mut(pid).filter(|row|!row.is_tombstone())}".to_owned()),
    );
    check(
        &mut failures,
        "the tombstone-visible accessor gained a filter",
        predicate_body(manager, "row_including_tombstones_mut")
            == Some("{self.get_mut(pid)}".to_owned()),
    );
    check(
        &mut failures,
        "only the reparenting walk may read tombstones for ancestry",
        predicate_body(manager, "reaper_ancestor")
            == Some("{self.get(pid).map(|row|(row.parent,!row.is_terminated()&&!row.exit_started,row.reaper.is_subreaper(),))}".to_owned())
            && tombstone_reports_terminated(source(&sources, "kernel/src/process/process.rs")),
    );
    record(
        &mut failures,
        "reaper ancestry lookup escaped its walk",
        validate_census(
            &census(&sources, |source, mask| method_call_offsets(source, mask, "reaper_ancestor")),
            &[("kernel/src/process/manager.rs", "impl ProcessManager::fn reparent_children_to_init", 1)],
        ),
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));

    // Anti-vacuity 1: a re-introduced raw lookup, written the way rustc would
    // accept it on one line.
    let raw_inline = manager.replacen(
        "        self.processes.live_row(&pid)\n    }\n\n    /// Get a mutable reference to a process",
        "        self.processes.get(&pid)\n    }\n\n    /// Get a mutable reference to a process",
        1,
    );
    assert_ne!(raw_inline, manager, "inline raw-lookup injection anchor");
    let raw_inline = with_replaced_source(&sources, "kernel/src/process/manager.rs", raw_inline);
    let raw_inline_failures =
        validate_census(&raw_keyed_row_lookup_census(&raw_inline), RAW_KEYED_ROW_LOOKUPS)
            .expect_err("an inline raw keyed lookup escaped the census");
    eprintln!("C1 inline raw-lookup mutation:\n{}", raw_inline_failures.join("\n"));
    assert_eq!(
        raw_inline_failures,
        ["+ kernel/src/process/manager.rs :: impl ProcessManager::fn get_process => get  (1 occurrences, expected none)"]
    );

    // Anti-vacuity 2: the SAME lookup wrapped the way rustfmt actually writes it,
    // with the break after `self`. This is the blind spot that made the recorded
    // census 31 instead of 53, and it is why the ratchet walks tokens.
    let raw_wrapped = manager.replacen(
        "        self.processes.live_row(&pid)\n    }\n\n    /// Get a mutable reference to a process",
        "        self\n            .processes\n            .get(&pid)\n    }\n\n    /// Get a mutable reference to a process",
        1,
    );
    assert_ne!(raw_wrapped, manager, "wrapped raw-lookup injection anchor");
    let raw_wrapped = with_replaced_source(&sources, "kernel/src/process/manager.rs", raw_wrapped);
    let raw_wrapped_failures =
        validate_census(&raw_keyed_row_lookup_census(&raw_wrapped), RAW_KEYED_ROW_LOOKUPS)
            .expect_err("a rustfmt-wrapped raw keyed lookup escaped the census");
    eprintln!("C1 wrapped raw-lookup mutation:\n{}", raw_wrapped_failures.join("\n"));
    assert_eq!(raw_wrapped_failures, raw_inline_failures);

    // C1 mutation A: a live query made tombstone-visible.
    let visible_live_query = manager.replacen(
        "    pub fn get_process_mut(&mut self, pid: ProcessId) -> Option<&mut Process> {\n        self.processes.live_row_mut(&pid)",
        "    pub fn get_process_mut(&mut self, pid: ProcessId) -> Option<&mut Process> {\n        self.processes.row_including_tombstones_mut(&pid)",
        1,
    );
    assert_ne!(visible_live_query, manager, "live-query mutation anchor");
    let visible_live_query =
        with_replaced_source(&sources, "kernel/src/process/manager.rs", visible_live_query);
    let visible_live_query_failures = validate_census(
        &tombstone_visible_row_lookup_census(&visible_live_query),
        TOMBSTONE_VISIBLE_ROW_LOOKUPS,
    )
    .expect_err("a live query made tombstone-visible escaped the census");
    eprintln!(
        "C1 tombstone-visible live-query mutation:\n{}",
        visible_live_query_failures.join("\n")
    );
    assert_eq!(
        visible_live_query_failures,
        ["+ kernel/src/process/manager.rs :: impl ProcessManager::fn get_process_mut  (1 occurrences, expected none)"]
    );

    // C1 mutation B: the reap arm made tombstone-blind.
    let blind_reaper = manager.replacen(
        "        let Some(row) = self.processes.row_including_tombstones_mut(&pid) else {\n            return ReapOutcome::Refused;",
        "        let Some(row) = self.processes.live_row_mut(&pid) else {\n            return ReapOutcome::Refused;",
        1,
    );
    assert_ne!(blind_reaper, manager, "blind-reaper mutation anchor");
    let blind_reaper =
        with_replaced_source(&sources, "kernel/src/process/manager.rs", blind_reaper);
    let blind_reaper_failures = validate_census(
        &tombstone_visible_row_lookup_census(&blind_reaper),
        TOMBSTONE_VISIBLE_ROW_LOOKUPS,
    )
    .expect_err("a reaper made tombstone-blind escaped the census");
    eprintln!(
        "C1 blind-reaper mutation:\n{}",
        blind_reaper_failures.join("\n")
    );
    assert_eq!(
        blind_reaper_failures,
        ["- kernel/src/process/manager.rs :: impl ProcessManager::fn reap_row  (expected 1, found none)"]
    );
}

#[test]
fn tombstone_row_state_is_the_single_authority() {
    let sources = rust_sources_below("kernel/src");
    let process = source(&sources, "kernel/src/process/process.rs");
    let mut failures = Vec::new();
    record(
        &mut failures,
        "RowState mention census changed",
        validate_census(&row_state_mention_census(&sources), ROW_STATE_MENTIONS),
    );
    check(
        &mut failures,
        "a tombstone stopped reporting is_terminated()",
        tombstone_reports_terminated(process),
    );
    check(
        &mut failures,
        "RowState stopped deriving the tombstone from the reap claim",
        row_state_derives_tombstone_from_the_reap_claim(process),
    );
    check(
        &mut failures,
        "the row lifetime gained a stored state field",
        !normalized_code(source(&sources, "kernel/src/process/process.rs"))
            .contains("row_state: RowState"),
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));

    // Anti-vacuity: drop the tombstone arm from the derived predicate. This is
    // the exact inversion `any_live_root_matches` cannot survive.
    let blind_to_tombstones = process.replacen(
        "matches!(self.row_state(), RowState::Zombie | RowState::Tombstone)",
        "matches!(self.row_state(), RowState::Zombie)",
        1,
    );
    assert_ne!(blind_to_tombstones, process, "tombstone-arm mutation anchor");
    assert!(!tombstone_reports_terminated(&blind_to_tombstones));
    let blind_to_tombstones =
        with_replaced_source(&sources, "kernel/src/process/process.rs", blind_to_tombstones);
    let blind_failures =
        validate_census(&row_state_mention_census(&blind_to_tombstones), ROW_STATE_MENTIONS)
            .expect_err("a dropped tombstone arm escaped the RowState census");
    eprintln!("D-1 dropped-tombstone-arm mutation:\n{}", blind_failures.join("\n"));
    assert_eq!(
        blind_failures,
        ["~ kernel/src/process/process.rs :: impl Process::fn is_terminated  (expected 2, found 1)"]
    );

    // Anti-vacuity: re-derive the predicate from `state` directly, i.e. give the
    // row a second authority on "has this terminated".
    let second_authority = process.replacen(
        "matches!(self.row_state(), RowState::Zombie | RowState::Tombstone)",
        "matches!(self.state, ProcessState::Terminated(_))",
        1,
    );
    assert_ne!(second_authority, process, "second-authority mutation anchor");
    assert!(!tombstone_reports_terminated(&second_authority));

    // Anti-vacuity: swap which reap claim yields a tombstone.
    let swapped = process.replacen(
        "None => RowState::Zombie,\n                Some(_) => RowState::Tombstone,",
        "None => RowState::Tombstone,\n                Some(_) => RowState::Zombie,",
        1,
    );
    assert_ne!(swapped, process, "swapped-reap-claim mutation anchor");
    assert!(!row_state_derives_tombstone_from_the_reap_claim(&swapped));
}

#[test]
fn init_row_builders_insert_only_after_all_fallible_steps() {
    let sources = rust_sources_below("kernel/src");
    let manager = source(&sources, "kernel/src/process/manager.rs");
    if let Err(failures) = validate_init_builder_insert_terminality(manager) {
        panic!("{}", failures.join("\n"));
    }

    let fallible_after = manager.replacen(
        "        self.processes.insert(pid, unpublished.commit());\n        Ok(())",
        "        self.processes.insert(pid, unpublished.commit());\n        self.map_kernel_pages_for_process(pid)?;\n        Ok(())",
        1,
    );
    assert_ne!(
        fallible_after, manager,
        "post-insert fallible-step injection anchor"
    );
    let fallible_after_failures = validate_init_builder_insert_terminality(&fallible_after)
        .expect_err("a fallible step after init-row insertion escaped the terminality ratchet");
    eprintln!(
        "F2 post-insert fallible-step mutation:\n{}",
        fallible_after_failures.join("\n")
    );
    assert_eq!(
        fallible_after_failures,
        ["init row builder build_process_at has a `?` fallible step after row insertion"]
    );

    let hoisted = manager.replacen(
        "        let thread =\n            self.create_main_thread_with_sp(&mut *process, stack_top, VirtAddr::new(initial_rsp))?;",
        "        self.processes.insert(pid, unpublished.commit());\n        let thread =\n            self.create_main_thread_with_sp(&mut *process, stack_top, VirtAddr::new(initial_rsp))?;",
        1,
    );
    assert_ne!(hoisted, manager, "init-row insert hoist anchor");
    let moved = hoisted.replacen(
        "        self.processes.insert(pid, unpublished.commit());\n        Ok(())",
        "        Ok(())",
        1,
    );
    assert_ne!(moved, hoisted, "terminal init-row insert removal anchor");
    let moved_failures = validate_init_builder_insert_terminality(&moved).expect_err(
        "an init-row insert hoisted above a fallible step escaped the terminality ratchet",
    );
    eprintln!("F2 hoisted-insert mutation:\n{}", moved_failures.join("\n"));
    assert_eq!(
        moved_failures,
        ["init row builder build_process_at has a `?` fallible step after row insertion"]
    );
}

#[test]
fn init_identity_mechanism_is_cfg_free() {
    let sources = rust_sources_below("kernel/src");
    let manager = source(&sources, "kernel/src/process/manager.rs");
    if let Err(failures) = validate_init_identity_mechanism_is_cfg_free(manager) {
        panic!("{}", failures.join("\n"));
    }

    let conditional = manager.replacen(
        "        let raw = self.next_pid.fetch_add(1, Ordering::SeqCst);",
        "        #[cfg(feature = \"testing\")]\n        let raw = self.next_pid.fetch_add(1, Ordering::SeqCst);",
        1,
    );
    assert_ne!(conditional, manager, "allocate_ordinary_pid injection anchor");
    assert!(validate_init_identity_mechanism_is_cfg_free(&conditional).is_err());
}

#[test]
fn init_shell_role_is_conferred_by_argument_not_pid() {
    let bsh = repo_text("libs/libbsh/src/lib.rs");
    let bsh_mask = code_mask(&bsh);
    assert!(method_comparison_offsets(&bsh, &bsh_mask, "raw", "2").is_empty());
    assert!(method_comparison_offsets(&bsh, &bsh_mask, "raw", "3").is_empty());
    let dispatch = function_body(&bsh, "main");
    assert!(call_offsets(dispatch, &code_mask(dispatch), "getpid").is_empty());
    assert_eq!(bsh.matches("\"--init-shell\"").count(), 1);
    assert_eq!(
        definition_offsets(&bsh, &bsh_mask, "run_init_shell").len(),
        1
    );
    assert_eq!(
        function_body(&bsh, "run_init_shell")
            .matches("load_rc_file(&mut ctx, \"/etc/init.js\")")
            .count(),
        1
    );

    let init = repo_text("userspace/programs/src/init.rs");
    assert_eq!(init.matches("b\"--init-shell\\0\"").count(), 1);
    let legacy_init_shell = repo_text("userspace/programs/src/init_shell.rs");
    assert_eq!(
        legacy_init_shell
            .matches("getpid().map(|p| p.raw()).unwrap_or(0) != 1")
            .count(),
        1
    );

    let main = repo_text("kernel/src/main.rs");
    assert_eq!(
        call_offsets(
            &main,
            &code_mask(&main),
            "run_x86_init_designation_gate"
        )
        .len(),
        1
    );
    let registry = repo_text("kernel/src/test_framework/registry.rs");
    let registry_mask = code_mask(&registry);
    let registry_entries = registry
        .match_indices("name: \"init_designation_oracle\"")
        .filter(|(offset, _)| enclosing_test_def(&registry, &registry_mask, *offset).is_some())
        .count();
    assert_eq!(registry_entries, 1);

    let harness = repo_text("docker/qemu/run-x86-boot-tests.sh");
    assert!(
        harness
            .matches("TEST:process:init_designation_oracle:PASS")
            .count()
            >= 2
    );
    assert!(harness.matches("INIT_DESIGNATION_ORACLE_LITERAL").count() >= 3);
}

#[test]
fn init_group_refusal_oracle_is_registered_and_directly_reachable() {
    let sources = rust_sources_below("kernel/src");
    assert!(validate_init_group_refusal_oracle_pins(&sources).is_ok());
}

#[test]
fn p5b_gate_scripts_keep_refusal_evidence_pinned() {
    let scripts = p5b_gate_script_sources();
    if let Err(failures) = validate_p5b_gate_script_pins(&scripts) {
        panic!("{}", failures.join("\n"));
    }
}

#[test]
fn kernel_stack_gate_scripts_keep_ownership_evidence_pinned() {
    let scripts = kstack_gate_script_sources();
    if let Err(failures) = validate_kstack_gate_script_pins(&scripts) {
        panic!("{}", failures.join("\n"));
    }
}

/// E1-10: a freed x86 kernel stack's frames wait on the stack window's
/// pending list until a flush covers them, while the stack's
/// `frames_released` count moves at the unmap. An oracle that samples used
/// frames with stacks still pending counts them as orphaned (ownership
/// stress) or as residual (exec detach), and a flush that lands between its
/// two samples moves them by frames freed before the first one.
/// `frame_allocator_used_frames`, which takes the oracles' used-frame
/// samples, flushes the stack window first.
#[test]
fn oracle_used_frame_samples_flush_the_stack_window_first() {
    let teardown = repo_text("kernel/src/tracing/providers/teardown.rs");
    let body = function_body(&teardown, "frame_allocator_used_frames");
    let flush = body.find("crate::memory::kva::flush(crate::memory::kva::WindowId::Stack);");
    let read = body.find("free_list_len_for_gate()");
    assert!(
        matches!((flush, read), (Some(flush), Some(read)) if flush < read),
        "frame_allocator_used_frames must flush the stack window before it reads the free list"
    );
}

#[test]
fn kernel_stack_gate_validator_rejects_a_deleted_pin() {
    let scripts = kstack_gate_script_sources();
    let x86 = source(&scripts, "docker/qemu/run-x86-boot-tests.sh");
    let pin_line = x86
        .lines()
        .find(|line| line.starts_with("KSTACK_OWNER_ORACLE_PATTERN="))
        .expect("x86 kernel-stack owner pin mutation anchor");
    let pin_with_newline = format!("{pin_line}\n");
    let deleted_pin = x86.replacen(&pin_with_newline, "", 1);
    assert_ne!(deleted_pin, x86, "x86 kernel-stack owner pin deletion");
    let deleted_pin = with_replaced_source(
        &scripts,
        "docker/qemu/run-x86-boot-tests.sh",
        deleted_pin,
    );
    assert!(validate_kstack_gate_script_pins(&deleted_pin).is_err());
}

/// The registration ratchet for the blocking-family censuses. A validator that
/// is defined but never invoked, or an anchor table that has been emptied, is a
/// ratchet in name only: the mutations it is supposed to catch pass silently.
/// Deleting any of these six `record(...)` calls from
/// `v3_structural_closures_are_exact`, or emptying any of the counted anchor
/// tables, reddens this test — which is what makes those delete-mutations
/// detectable.
#[test]
fn blocking_family_ratchets_are_registered_and_nonvacuous() {
    let suite = repo_text("tests/teardown_structure.rs");
    let body = function_body(&suite, "v3_structural_closures_are_exact");
    let mask = code_mask(body);
    for validator in [
        "validate_blocking_primitives",
        "validate_blocked_state_publications",
        "validate_blocked_state_publication_family",
        "validate_opaque_thread_state_stores",
        "validate_thread_state_constructions",
        "validate_thread_state_aliases",
    ] {
        assert_eq!(
            call_offsets(body, &mask, validator).len(),
            1,
            "{validator} must be invoked exactly once from v3_structural_closures_are_exact"
        );
    }
    assert!(!BLOCKING_PRIMITIVES.is_empty());
    assert!(!BLOCKED_STATE_PUBLICATIONS.is_empty());
    assert!(!OPAQUE_THREAD_STATE_STORES.is_empty());
    assert!(!THREAD_STATE_CONSTRUCTIONS.is_empty());

    // Census D's table is empty *by design* — emptiness is the invariant it
    // holds, so a row count cannot stand in for non-vacuity. A positive control
    // does: the census must actually see a renaming when one exists, and the
    // validator must fail on it. Deleting the alias census reddens this.
    let aliased = with_synthetic_source(
        &[],
        "kernel/src/task/synthetic_alias_control.rs",
        "use crate::task::thread::ThreadState as TS;\npub fn park(t: &mut Thread) { t.state = TS::Blocked; }",
    );
    assert!(!census(&aliased, thread_state_alias_offsets).is_empty());
    assert!(validate_thread_state_aliases(&aliased).is_err());
}

/// The visibility widening, proven by contrast rather than asserted. The census
/// must see a `pub(crate)` family member; the predicate it replaced must not.
/// Restoring the `pub` filter therefore reddens this test, and the inventory row
/// it used to hide is pinned here by name.
#[test]
fn blocking_primitive_census_sees_pub_crate_members() {
    let sources = rust_sources_below("kernel/src");

    assert!(
        BLOCKING_PRIMITIVES.iter().any(|(path, item, _)| {
            *path == "kernel/src/task/waitqueue.rs"
                && *item == "impl WaitQueue::fn begin_wait_if"
        }),
        "the pub(crate) member the visibility filter hid must be in the inventory"
    );

    let probe = with_synthetic_source(
        &sources,
        "kernel/src/task/synthetic_pub_crate_blocking.rs",
        "pub(crate) fn block_current_probe() {}",
    );
    let anchor = (
        "kernel/src/task/synthetic_pub_crate_blocking.rs".to_owned(),
        "fn block_current_probe".to_owned(),
    );

    // The predicate that used to gate the census, kept only as the control arm:
    // the token before `fn` in `pub(crate) fn` is `)`, so the probe is invisible.
    let visibility_filtered = census(&probe, |source, mask| {
        BLOCKING_NAME_PREFIXES
            .iter()
            .flat_map(|prefix| {
                definition_prefix_offsets(source, mask, prefix)
                    .into_iter()
                    .filter_map(|(keyword, brace)| {
                        preceded_by_keyword(source, mask, keyword, "pub").then_some(brace)
                    })
            })
            .collect()
    });
    assert!(!visibility_filtered.contains_key(&anchor));
    assert!(census(&probe, blocking_primitive_offsets).contains_key(&anchor));
    assert!(validate_blocking_primitives(&probe).is_err());
}

#[test]
fn v3_structural_closures_are_exact() {
    let sources = rust_sources_below("kernel/src");
    let mut failures = Vec::new();
    record(
        &mut failures,
        "process-exit entry-point ratchet changed",
        validate_exit_process_entry_points(&sources),
    );
    record(
        &mut failures,
        "the P0 blocking-primitive inventory changed",
        validate_blocking_primitives(&sources),
    );
    record(
        &mut failures,
        "blocked-state publications changed",
        validate_blocked_state_publications(&sources),
    );
    record(
        &mut failures,
        "a blocked state is published outside the blocking-primitive family",
        validate_blocked_state_publication_family(&sources),
    );
    record(
        &mut failures,
        "a blocked state is published without a ready-queue departure",
        validate_blocked_publication_departs_ready_queue(&sources),
    );
    record(
        &mut failures,
        "a blocking-primitive caller open-codes a post-condition the primitive owns",
        validate_block_family_callers_own_no_departure(&sources),
    );
    record(
        &mut failures,
        "the remove_from_ready_queue call-site census changed",
        validate_remove_from_ready_queue_call_sites(&sources),
    );
    record(
        &mut failures,
        "opaque thread-state stores changed",
        validate_opaque_thread_state_stores(&sources),
    );
    record(
        &mut failures,
        "thread-state constructions changed",
        validate_thread_state_constructions(&sources),
    );
    record(
        &mut failures,
        "ThreadState import aliases changed",
        validate_thread_state_aliases(&sources),
    );
    record(
        &mut failures,
        "thread_group_id writers changed",
        validate_group_writes(&sources),
    );
    record(
        &mut failures,
        "init-group refusal consultations changed",
        validate_init_group_refusal_consultations(&sources),
    );
    record(
        &mut failures,
        "designated-init readers changed",
        validate_designated_init_reads(&sources),
    );
    record_unit(
        &mut failures,
        "init-group refusal moved outside the pre-allocation window",
        validate_init_group_refusal_ordering(source(
            &sources,
            "kernel/src/syscall/clone.rs",
        )),
    );
    record(
        &mut failures,
        "raw scheduler-lock acquisitions outside the instrumented wrappers",
        validate_census(
            &census(&sources, |source, mask| {
                identifier_suffix_offsets(source, mask, "SCHEDULER")
                    .into_iter()
                    .filter(|offset| {
                        code_follows(source, mask, offset + "SCHEDULER".len(), ".lock()")
                            || code_follows(
                                source,
                                mask,
                                offset + "SCHEDULER".len(),
                                ".try_lock()",
                            )
                    })
                    .collect()
            }),
            RAW_SCHEDULER_LOCK_SITES,
        ),
    );
    record(
        &mut failures,
        "btrt::on_process_exit callers",
        validate_census(
            &census(&sources, |source, mask| {
                call_offsets(source, mask, "on_process_exit")
            }),
            BTRT_PROCESS_EXIT_REPORTS,
        ),
    );

    let provider = source(&sources, "kernel/src/tracing/providers/teardown.rs");
    let scheduler = source(&sources, "kernel/src/task/scheduler.rs");
    check(
        &mut failures,
        "EXIT_SGI_SENT counter declaration changed",
        provider.matches("counter!(EXIT_SGI_SENT,").count() == 1,
    );
    check(
        &mut failures,
        "EXIT_KICK_PUBLISHED counter declaration changed",
        provider.matches("counter!(EXIT_KICK_PUBLISHED,").count() == 1,
    );
    record_unit(
        &mut failures,
        "EXIT_SGI_SENT escaped the teardown-only producer",
        validate_exit_sgi_is_teardown_only(&sources),
    );
    let expedite_present = scheduler.contains("fn send_exit_expedite_sgi(");
    check(
        &mut failures,
        "send_exit_expedite_sgi disappeared",
        expedite_present,
    );
    if expedite_present {
        let expedite = function_body(scheduler, "send_exit_expedite_sgi");
        check(
            &mut failures,
            "send_exit_expedite_sgi EXIT_SGI_SENT count changed",
            expedite.matches("EXIT_SGI_SENT").count() == 1,
        );
        check(
            &mut failures,
            "send_exit_expedite_sgi EXIT_KICK_PUBLISHED count changed",
            expedite
                .matches("trace_count!(EXIT_KICK_PUBLISHED)")
                .count()
                == 1,
        );
        check(
            &mut failures,
            "exit kick must be published before the SGI is sent",
            matches!(
                (
                    expedite.find("slot.publish("),
                    expedite.find("gic::send_sgi(")
                ),
                (Some(publish), Some(send)) if publish < send
            ),
        );
        check(
            &mut failures,
            "send_exit_expedite_sgi regained current_thread coupling",
            !expedite.contains("current_thread"),
        );
    }
    check(
        &mut failures,
        "send_exit_expedite_sgi occurrence count changed",
        scheduler.matches("send_exit_expedite_sgi(").count() == 1,
    );
    check(
        &mut failures,
        "KickSlot disappeared",
        provider.contains("struct KickSlot"),
    );
    check(
        &mut failures,
        "KickSlot pid field changed",
        provider.contains("pub(crate) pid: AtomicU64"),
    );
    check(
        &mut failures,
        "KickSlot at field changed",
        provider.contains("pub(crate) at: AtomicU64"),
    );
    check(
        &mut failures,
        "KickSlot state field changed",
        provider.contains("pub(crate) state: AtomicU64"),
    );
    check(
        &mut failures,
        "provider gained an EXIT_SGI_SENT producer",
        !provider.contains("trace_count!(EXIT_SGI_SENT"),
    );
    check(
        &mut failures,
        "provider gained an EXIT_KICK_PUBLISHED producer",
        !provider.contains("trace_count!(EXIT_KICK_PUBLISHED"),
    );

    let process_mod = source(&sources, "kernel/src/process/mod.rs");
    check(
        &mut failures,
        "RetirementReceipt is no longer crate-visible",
        process_mod.contains("pub(crate) struct RetirementReceipt"),
    );
    check(
        &mut failures,
        "RetirementReceipt became public",
        !process_mod.contains("pub struct RetirementReceipt"),
    );
    check(
        &mut failures,
        "RetirementReceipt::from_reclaim became public",
        !process_mod.contains("pub fn from_reclaim"),
    );
    let receipt_drop_present = process_mod.contains("fn drop(");
    check(
        &mut failures,
        "RetirementReceipt Drop disappeared",
        receipt_drop_present,
    );
    if receipt_drop_present {
        check(
            &mut failures,
            "RetirementReceipt Drop no longer enqueues reclaim",
            function_body(process_mod, "drop").contains("enqueue_process_reclaim("),
        );
    }

    let process = source(&sources, "kernel/src/process/process.rs");
    for state in ["Absent", "Pending", "Claimed", "Completed"] {
        check(
            &mut failures,
            &format!("process teardown state disappeared: {state}"),
            process.contains(state),
        );
    }
    check(
        &mut failures,
        "report_marker was restored",
        !process.contains("report_marker"),
    );
    check(
        &mut failures,
        "claim_exit_slot was restored",
        !process.contains("claim_exit_slot"),
    );
    check(
        &mut failures,
        "a process-local record_exit helper was restored",
        !process.contains("fn record_exit"),
    );
    check(
        &mut failures,
        "process.rs gained a record_exit call outside the exit-tally seam",
        process.matches("record_exit(").count()
            == process
                .matches("crate::task::exit_tally::record_exit(")
                .count(),
    );
    check(
        &mut failures,
        "scheduler-side record_exit was restored",
        !source(&sources, "kernel/src/task/process_task.rs").contains("record_exit("),
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn phase_one_retirement_fence_and_lock_domains_are_structural() {
    let sources = rust_sources_below("kernel/src");
    let mut failures = Vec::new();
    let process = source(&sources, "kernel/src/task/process_task.rs");
    let scheduler = source(&sources, "kernel/src/task/scheduler.rs");
    let manager = source(&sources, "kernel/src/process/manager.rs");
    let ttbr0 = source(&sources, "kernel/src/arch_impl/aarch64/ttbr0.rs");
    let provider = source(&sources, "kernel/src/tracing/providers/teardown.rs");

    assert_eq!(
        process.matches("static PENDING_PROCESS_RECLAIMS:").count(),
        1
    );
    assert_eq!(
        process.matches("static PARKED_PROCESS_RECLAIMS:").count(),
        1
    );
    assert!(process.contains("last_pass: u32"));
    assert!(process.contains("proof_failures: u8"));
    assert!(process.contains("parked: Option<ParkRecord>"));
    assert!(process.contains("fence_at_park: scheduler::RetirementFence"));
    assert!(process.contains("row_epoch_at_park: u64"));
    assert!(process.contains("age_epoch_sum_at_park: u64"));
    assert!(process.contains("const PARK_AGE_BACKSTOP_EPOCHS: u64 = 64"));

    let drain = function_body(
        source(&sources, "kernel/src/task/reclaim_drain.rs"),
        "reclaim_deferred_process_resources",
    );
    assert_eq!(drain.matches("RECLAIM_PASS_ID").count(), 1);
    assert!(drain.contains(".fetch_add(1, Ordering::Relaxed)"));
    let cycle = function_body(process, "reclaim_deferred_process_resources_for_pass");
    assert!(
        cycle.find("unpark_sweep();").unwrap() < cycle.find("PENDING_PROCESS_RECLAIMS").unwrap()
    );
    assert!(cycle.contains("reclaim.last_pass = my_pass"));
    assert!(cycle.contains("pending.swap_remove(index)"));
    assert!(cycle.contains("reclaim.cached_root_is_live()"));
    assert!(cycle.contains("reclaim.live_row_names_root()"));

    let lock_free = function_body(process, "lock_free_root_proof");
    assert!(lock_free.contains("fence_elapsed(&self.after_epoch)"));
    record_unit(
        &mut failures,
        "shared root proof lost an architecture leg or gained a lock",
        validate_root_proof_architecture_legs(&sources),
    );
    record_unit(
        &mut failures,
        "cached_ttbr0 gained a second or non-aarch64 writer",
        validate_cached_ttbr0_single_writer(&sources),
    );
    record(
        &mut failures,
        "deferred-reclaim drain site set changed",
        validate_deferred_reclaim_drain_sites(&sources),
    );
    record_unit(
        &mut failures,
        "x86 interrupt-return epoch stamp gained work",
        validate_x86_epoch_stamp_is_minimal(&sources),
    );

    let park = function_body(process, "park_reclaim");
    assert!(park.contains("let snapshot_at_park = scheduler::RetirementSnapshot::capture();"));
    assert!(park.contains("let fence_at_park = snapshot_at_park.as_fence();"));
    assert!(!park.contains("reclaim.after_epoch"));
    let unpark = function_body(
        source(&sources, "kernel/src/task/reclaim_queue.rs"),
        "unpark_sweep_with_snapshot",
    );
    // The sweep holds only the parked queue, and hands each ended park to the
    // pending queue's publisher after that hold (#3385 review).
    assert!(!unpark.contains("PENDING_PROCESS_RECLAIMS"));
    assert!(
        unpark.find("PARKED_PROCESS_RECLAIMS.lock()").unwrap()
            < unpark.find("push_pending_or_abandon(").unwrap()
    );

    assert!(scheduler.contains("pub(crate) struct RetirementFence"));
    assert!(scheduler.contains("pub(crate) struct RetirementSnapshot"));
    let capture = function_body(scheduler, "capture");
    assert!(capture.contains("core::sync::atomic::fence(Ordering::Acquire)"));
    let elapsed = function_body(scheduler, "fence_elapsed");
    assert!(
        elapsed.find("fence.online_mask == 0").unwrap()
            < elapsed.find("(0..MAX_CPUS).all").unwrap()
    );
    let stack_reclaim = function_body(scheduler, "reclaim_terminated_threads");
    assert!(
        stack_reclaim.find("retirement_grace_elapsed").unwrap()
            < stack_reclaim.find("is_kernel_stack_slot_live").unwrap()
    );

    record(
        &mut failures,
        "ROW_REMOVAL_EPOCH bump sites",
        validate_census(
            &census(&sources, |source, mask| {
                call_offsets(source, mask, "note_process_row_removed")
            }),
            ROW_REMOVAL_EPOCH_BUMPS,
        ),
    );
    // P6a PR-2 inverts this tripwire. Its NAME was written for the post-P6a world
    // and its predicate for the pre-P6a one; the phase makes the name true rather
    // than deleting the check. `remove_process` survives as the unconditional
    // destructor's public entry point, but the raw removal now lives in
    // `take_row_unconditionally`, which both it and the join's `remove_row_joined`
    // delegate to. Re-introducing the raw removal in `remove_process` reddens this.
    check(
        &mut failures,
        "remove_process no longer removes the process row",
        manager.contains("fn remove_process(")
            && !function_body(manager, "remove_process").contains("self.processes.remove(&pid)")
            && function_body(manager, "remove_process").contains("take_row_unconditionally"),
    );
    check(
        &mut failures,
        "the row destructor is no longer a single raw removal",
        function_body(manager, "take_row_unconditionally").contains("self.processes.remove(&pid)"),
    );
    check(
        &mut failures,
        "the join's removal stopped asserting all three retention terms",
        {
            let joined = function_body(manager, "remove_row_joined");
            joined.contains("is_reaped()")
                && joined.contains("is_retired()")
                && joined.contains("ledger_settled()")
                && joined.contains("take_row_unconditionally")
        },
    );
    check(
        &mut failures,
        "local TTBR0 root read changed",
        ttbr0.contains("core::arch::asm!(\"mrs {}, ttbr0_el1\""),
    );

    for counter in [
        "ROOT_PROOF_BLOCKED_EPOCH",
        "ROOT_PROOF_BLOCKED_HW",
        "ROOT_PROOF_BLOCKED_SHADOW",
        "ROOT_PROOF_BLOCKED_CACHED",
        "ROOT_PROOF_BLOCKED_LIVE_ROW",
        "RETIRE_EMPTY_ONLINE_MASK",
    ] {
        check(
            &mut failures,
            &format!("retirement counter disappeared: {counter}"),
            provider.contains(counter),
        );
    }
    let declaration_only = provider
        .split_once("// Declaration-only until the phase named in PLAN.md.")
        .and_then(|(_, after)| {
            after
                .split_once("pub const COUNTER_COUNT")
                .map(|(declarations, _)| declarations)
        });
    check(
        &mut failures,
        "declaration-only counter boundaries changed",
        declaration_only.is_some(),
    );
    if let Some(declaration_only) = declaration_only {
        check(
            &mut failures,
            "RECLAIM_PASS_SKIPPED became declaration-only",
            !declaration_only.contains("RECLAIM_PASS_SKIPPED"),
        );
        check(
            &mut failures,
            "RETIRE_EMPTY_ONLINE_MASK became declaration-only",
            !declaration_only.contains("RETIRE_EMPTY_ONLINE_MASK"),
        );
    }

    let registry = source(&sources, "kernel/src/test_framework/registry.rs");
    check(
        &mut failures,
        "retirement_fence_gate registry entry disappeared",
        registry.contains("name: \"retirement_fence_gate\""),
    );
    check(
        &mut failures,
        "reclaim_progress_gate registry entry disappeared",
        registry.contains("name: \"reclaim_progress_gate\""),
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn all_phase_zero_counters_have_registered_readers_and_honest_runtime_gates() {
    let sources = rust_sources_below("kernel/src");
    let provider = source(&sources, "kernel/src/tracing/providers/teardown.rs");
    let declarations: BTreeSet<_> = provider
        .split("counter!(")
        .skip(1)
        .filter_map(|rest| {
            rest.trim_start()
                .split_once(',')
                .map(|(name, _)| name.trim().to_owned())
        })
        .filter(|name| name != "$name")
        .collect();
    let inventory = provider
        .split("pub static COUNTERS")
        .nth(1)
        .expect("COUNTERS inventory")
        .split("];")
        .next()
        .expect("COUNTERS terminator");
    let readers: BTreeSet<_> = inventory
        .lines()
        .filter_map(|line| line.trim().strip_prefix('&'))
        .filter_map(|rest| rest.strip_suffix(','))
        .map(str::to_owned)
        .collect();
    // P6a PR-2 re-pin, derived per delta: 83 + TOMBSTONE_RESIDENT (the gauge)
    // + TOMBSTONE_REMOVED (the removal counter) + RECLAIM_ABANDONED_UNQUEUED
    // (binding condition C2 path (c), which requires `abandon_unqueued_reclaim`
    // to gain a counter in this PR) = 86. The two TOMBSTONE_JOIN counters were
    // already declared in PR-1 and are not part of this delta.
    // #653 adds RECLAIM_PASS_SELECTION_CAPPED, the production drain's
    // selection-cap counter, for 87. G35 adds PT_RECLAIM_NONEMPTY, for 88.
    // E1-3 removes FRAME_LOST_CONTENDED with LostContended, for 87.
    // DEV-320 adds the four EXIT_RETIRE_* counters of exit-time retirement, for 91.
    assert_eq!(declarations.len(), 91);
    assert_eq!(
        readers, declarations,
        "every counter must have an inventory reader"
    );
    assert!(provider.contains("core::array::from_fn(|index| COUNTERS[index].aggregate())"));
    assert!(provider.contains("for iteration in 0..64"));
    assert!(provider.contains("reset_boot_test_pid_counts();"));
    assert!(provider.contains("for pid in pairing_child_pids"));
    for exact_failure in [
        "adapted-site per-PID defer proof was absent",
        "adapted-site per-PID defer proof was duplicated",
        "adapted-site per-PID reclaim proof was absent",
        "adapted-site per-PID reclaim proof was duplicated",
    ] {
        assert!(provider.contains(exact_failure));
    }
    assert!(!provider.contains("deferred_delta != reclaimed_delta || reclaimed_delta < 64"));
    assert!(!provider.contains("TeardownPairingEvidence"));
    assert!(!provider.contains("defer_reclaim_events_are_paired("));
    assert!(!provider.contains("deferred_pids"));
    assert!(!provider.contains("iter_events()"));
    assert!(!provider.contains("TRACE_BUFFERS"));
    assert!(!provider.contains("super::disable_all()"));
    assert!(!provider.contains("crate::tracing::enable()"));
    assert!(!provider.contains("crate::tracing::disable()"));
    assert!(!provider.contains("TEARDOWN_PROVIDER.enable_all()"));
    assert!(!provider.contains("TEARDOWN_PROVIDER.disable_all()"));
    assert!(source(&sources, "kernel/src/task/process_task.rs").contains("for tid in 1..=17"));
    assert_eq!(
        function_body(provider, "exit_kick_protocol_gate_test")
            .matches("EXIT_SGI_SENT.aggregate()")
            .count(),
        5
    );
    assert!(!provider.contains("TEARDOWN_ENTRY_GROUP.aggregate()"));

    let declaration_only = provider
        .split("// Declaration-only until the phase named in PLAN.md.")
        .nth(1)
        .expect("declaration-only counter boundary");
    assert!(declaration_only.contains("counter!(TEARDOWN_ENTRY_GROUP,"));
    assert!(declaration_only.contains("counter!(EXIT_REQUEST_OBSERVED,"));
    assert!(!declaration_only.contains("counter!(EXIT_SGI_SENT,"));
    assert!(!declaration_only.contains("counter!(EXIT_KICK_PUBLISHED,"));
    assert!(!declaration_only.contains("counter!(RECEIPT_DROPPED_UNRETIRED,"));
    // P6a PR-2, a deliberate and derived edit to this boundary: the two
    // TOMBSTONE_JOIN counters left the declaration-only region because this phase
    // gave them their producers. The tombstone gauge and its removal counter are
    // new and were never declaration-only.
    assert!(!declaration_only.contains("counter!(\n    TOMBSTONE_JOIN_REAP_SECOND,"));
    assert!(!declaration_only.contains("counter!(\n    TOMBSTONE_JOIN_RETIRE_SECOND,"));
    assert!(!declaration_only.contains("counter!(TOMBSTONE_RESIDENT,"));
    assert!(!declaration_only.contains("counter!(TOMBSTONE_REMOVED,"));

    let registry = source(&sources, "kernel/src/test_framework/registry.rs");
    // P6a PR-2, review finding B1: the censuses above pin that the join oracle
    // EXISTS; they cannot see whether anything runs it. Gate extra (g)'s only
    // evidence is the oracle's own marker, so both of its drivers are pinned
    // here — the aarch64 registry entry and the x86 explicit call in main.rs.
    // Deleting either used to leave all structural suites, `[BOOT_TESTS:PASS]`
    // and the x86 gate green while silently removing that evidence.
    assert!(registry.contains("name: \"tombstone_join_oracle\""));
    assert!(source(&sources, "kernel/src/main.rs")
        .contains("teardown::run_x86_tombstone_join_gate();"));
    assert!(registry.contains("name: \"fork_exit_defer_reclaim_pairing_test\""));
    assert!(registry.contains("name: \"deferred_fault_ring_overflow_injection\""));
    assert!(registry.contains("name: \"exit_kick_protocol_gate\""));
    assert!(registry.contains("name: \"retirement_receipt_drop_gate\""));

    let aarch64_gate = repo_text("docker/qemu/run-aarch64-full-test.sh");
    assert!(aarch64_gate.contains("./run-aarch64-full-test.sh [--rebuild] [--boot-tests-only]"));
    assert!(aarch64_gate.contains("--rebuild) REBUILD=true"));
    assert!(aarch64_gate.contains("cargo build --release --features boot_tests"));
    assert!(aarch64_gate.contains("--boot-tests-only"));
    assert!(aarch64_gate.contains("grep -q \"\\[BOOT_TESTS:PASS\\]\""));
}

#[test]
fn exec_detach_oracle_pins_pre_exec_group_reachability_control() {
    let provider = repo_text("kernel/src/tracing/providers/teardown.rs");
    let oracle = function_body(&provider, "exec_detach_oracle_test");
    let oracle_mask = code_mask(oracle);

    assert_eq!(
        identifier_offsets(oracle, &oracle_mask, "signal_thread_group_for_test").len(),
        3,
        "exec detach oracle must retain all three group-kill probes"
    );
    // Ruling S2: before the exec a kill aimed at the process reaches the
    // member and the leader; after it, the process's ID reaches the exec'd row
    // alone and the member's old row ID reaches no row, which needs no take.
    assert_eq!(
        identifier_offsets(oracle, &oracle_mask, "take_pending_signal_for_test").len(),
        3,
        "exec detach oracle must retain all three signal-delivery observations"
    );
    assert_eq!(
        code_offsets(oracle, &oracle_mask, "old_group_reached_pre += 1;").len(),
        1,
        "exec detach oracle must count the pre-exec reachability control exactly once"
    );

    let pre_exec_probe = oracle
        .find("let old_group_pre_count =")
        .expect("exec detach oracle pre-exec group-kill probe");
    let failed_exec = oracle
        .find("let failed_exec =")
        .expect("exec detach oracle failed-exec arm");
    let successful_exec = oracle
        .find("let successful_exec =")
        .expect("exec detach oracle successful-exec arm");
    let post_exec_probe = oracle
        .find("let group_post_count =")
        .expect("exec detach oracle post-exec group probe");
    assert!(
        pre_exec_probe < failed_exec
            && failed_exec < successful_exec
            && successful_exec < post_exec_probe,
        "exec detach group-kill controls are out of order"
    );
}

#[test]
fn creating_dispatch_refusal_oracle_is_registered_and_pinned() {
    const FORMAT_STRING: &str = "[CREATING_DISPATCH_ORACLE:aarch64:injected=1:refused_via_dispatch=1:requeue_retried=1:dispatched_after_publish=1:balance=0:leaf_residual={}:user_stack_residual={}]";
    const OBSERVED_ARGUMENTS: &str =
        "\",\n        leaf_residual,\n        user_stack_residual\n    );";
    const GATE_LITERAL: &str = "[CREATING_DISPATCH_ORACLE:aarch64:injected=1:refused_via_dispatch=1:requeue_retried=1:dispatched_after_publish=1:balance=0:leaf_residual=0:user_stack_residual=0]";

    let provider = repo_text("kernel/src/tracing/providers/teardown.rs");
    let oracle = function_body(&provider, "creating_dispatch_refusal_test");
    let oracle_mask = code_mask(oracle);
    assert_eq!(oracle.matches(FORMAT_STRING).count(), 1);
    let marker = oracle
        .find(FORMAT_STRING)
        .expect("creating-dispatch observed marker format string");
    assert!(
        oracle[marker + FORMAT_STRING.len()..].starts_with(OBSERVED_ARGUMENTS),
        "creating-dispatch residual marker fields are not fed by the measured variables"
    );
    let diag = oracle
        .find("[CREATING_DISPATCH_ORACLE_DIAG:aarch64:")
        .expect("creating-dispatch diagnostic marker");
    for (constant, declaration, comparison) in [
        (
            "EXPECTED_LEAF_RESIDUAL",
            "const EXPECTED_LEAF_RESIDUAL: u64 = 0;",
            "if leaf_residual != EXPECTED_LEAF_RESIDUAL && first_failure.is_none() {",
        ),
        (
            "EXPECTED_USER_STACK_RESIDUAL",
            "const EXPECTED_USER_STACK_RESIDUAL: i64 = 0;",
            "if user_stack_residual != EXPECTED_USER_STACK_RESIDUAL && first_failure.is_none() {",
        ),
    ] {
        assert!(
            oracle.contains(declaration),
            "creating-dispatch residual constant changed for {constant}"
        );
        let comparison_offset = oracle
            .find(comparison)
            .expect("creating-dispatch residual comparison");
        assert!(
            comparison_offset < diag,
            "creating-dispatch residual comparison moved after diagnostics for {constant}"
        );
        assert_eq!(
            identifier_offsets(oracle, &oracle_mask, constant).len(),
            2,
            "creating-dispatch residual constant census changed for {constant}"
        );
    }
    for (residual, expected) in [("leaf_residual", 4), ("user_stack_residual", 4)] {
        assert_eq!(
            identifier_offsets(oracle, &oracle_mask, residual).len(),
            expected,
            "creating-dispatch residual census changed for {residual}"
        );
    }
    assert_eq!(
        identifier_offsets(oracle, &oracle_mask, "spawn_on_cpu_for_test").len(),
        1
    );
    assert_eq!(
        identifier_offsets(oracle, &oracle_mask, "force_unpublished_for_test").len(),
        1
    );
    assert!(identifier_offsets(oracle, &oracle_mask, "Thread::new_kernel").is_empty());
    assert!(identifier_offsets(oracle, &oracle_mask, "set_main_thread").is_empty());
    assert_eq!(
        identifier_offsets(oracle, &oracle_mask, "CpuContext::new_kernel_thread").len(),
        1
    );
    assert!(oracle.contains("process_thread.blocked_in_syscall = true;"));
    assert!(identifier_offsets(oracle, &oracle_mask, "kernel_stack_allocation").is_empty());
    assert!(identifier_offsets(oracle, &oracle_mask, "refuse_unpublished_dispatch").is_empty());
    assert!(oracle.contains("if observed >= 2"));
    assert!(oracle.contains("process.set_ready();"));
    assert!(oracle.contains("process_thread.context.x1 = root;"));
    assert!(oracle.contains("boot_root_reference_blockers(&reclaim)"));
    assert!(oracle.contains("boot_restore_process_resources(process, reclaim)?"));
    assert!(oracle.contains(
        "creating-dispatch root retained a hardware/shadow/cached reference at retirement"
    ));
    for field in [
        ":root_release_done={}",
        ":probe_hw_clear={}",
        ":probe_shadow_clear={}",
        ":probe_cached_clear={}",
        ":retire_hw_blocked={}",
        ":retire_shadow_blocked={}",
        ":retire_cached_blocked={}",
    ] {
        assert!(oracle.contains(field));
    }
    for (identifier, expected) in [
        ("reclaim_progress_sample", 3),
        ("nudge_retirement_grace_for_test", 2),
        ("boot_reclaim_deferred_process_resources", 2),
        ("reclaim_terminated_threads", 2),
        ("boot_reclaim_queue_census", 1),
    ] {
        assert_eq!(
            identifier_offsets(oracle, &oracle_mask, identifier).len(),
            expected,
            "creating-dispatch settle census changed for {identifier}"
        );
    }
    let progress_sample = function_body(oracle, "reclaim_progress_sample");
    let progress_sample_mask = code_mask(progress_sample);
    for counter in [
        "PT_RETIRE_BUDGET_REQUEUED",
        "PT_TABLE_FRAMES_RETURNED",
        "PT_ROOTS_RETIRED",
        "TEARDOWN_RECLAIM",
    ] {
        assert_eq!(
            identifier_offsets(progress_sample, &progress_sample_mask, counter).len(),
            1,
            "creating-dispatch settle counter census changed for {counter}"
        );
    }
    assert!(oracle.contains("next_sample == settle_sample"));
    assert!(oracle.contains("stable_rounds >= 3"));
    assert_eq!(
        identifier_offsets(oracle, &oracle_mask, "retirement_grace_target").len(),
        1
    );
    assert_eq!(
        identifier_offsets(oracle, &oracle_mask, "retirement_grace_elapsed").len(),
        1
    );
    assert!(oracle.contains(":settle_rounds={}"));
    assert!(oracle.contains("[TEST:process:creating_dispatch_refusal:PASS]"));

    let probe_entry = function_body(&provider, "creating_dispatch_probe_entry");
    assert!(probe_entry.contains("quiesce_probe_ttbr0_for_test(thread_id, root)"));
    let context_switch = repo_text("kernel/src/arch_impl/aarch64/context_switch.rs");
    let quiesce = function_body(&context_switch, "quiesce_probe_ttbr0_for_test");
    assert!(quiesce.contains("super::ttbr0::quiesce_ttbr0_for_exit();"));
    assert!(quiesce.contains("set_thread_cached_ttbr0(thread, 0);"));
    assert!(quiesce.contains("local_ttbr0_root()"));
    assert!(quiesce.contains("is_ttbr0_root_live_in_mask(root, 1 << cpu_id)"));

    let registry = repo_text("kernel/src/test_framework/registry.rs");
    let registry_mask = code_mask(&registry);
    let registrations =
        identifier_offsets(&registry, &registry_mask, "creating_dispatch_refusal_test");
    assert_eq!(registrations.len(), 1);
    let test_def = enclosing_test_def(&registry, &registry_mask, registrations[0])
        .expect("creating-dispatch refusal registry entry");
    assert!(test_def.contains("name: \"creating_dispatch_refusal\""));
    assert!(test_def.contains("arch: Arch::Aarch64"));
    assert!(test_def.contains("stage: TestStage::PostScheduler"));

    let gate = repo_text("docker/qemu/run-aarch64-full-test.sh");
    assert_eq!(gate.matches(GATE_LITERAL).count(), 1);
    assert!(
        gate.contains("FAIL_REASON=\"Phase 1: missing creating-dispatch refusal oracle marker\"")
    );
}

#[test]
fn aarch64_exit_kick_waits_are_progress_bounded() {
    let provider = repo_text("kernel/src/tracing/providers/teardown.rs");
    let gate = function_body(&provider, "exit_kick_protocol_gate_test");
    assert!(provider.contains("const EXIT_KICK_GATE_CEILING_MILLISECONDS: u64 = 45_000;"));
    for required in [
        "const FIRST_PROGRESS_WINDOW_MILLISECONDS: u64 = 8_000;",
        "const NO_PROGRESS_WINDOW_MILLISECONDS: u64 = 3_000;",
        "const ABSOLUTE_WAIT_CEILING_MILLISECONDS: u64 = 15_000;",
        "const GATE_CEILING_MILLISECONDS: u64 = EXIT_KICK_GATE_CEILING_MILLISECONDS;",
        "const RESCHED_REKICK_INTERVAL_MILLISECONDS: u64 = 50;",
        "const CNTVCT_STALL_SAMPLE_INTERVAL_ITERATIONS: u64 = 100_000;",
        "It cannot lose the race against the five-second soft-lockup detector",
        "if counter_frequency_hz == 0",
        "let counter_delta = crate::arch_impl::aarch64::timer::elapsed_ticks(",
        "if counter_delta == 0",
        "progress_current.advanced_from(last_progress)",
        "let no_progress_deadline_elapsed =",
        "crate::arch_impl::aarch64::timer::elapsed_ticks(last_advance, wait_start)",
        ".saturating_add(no_progress_ticks);",
        "let progress_deadline_elapsed =",
        "core::cmp::max(first_progress_ticks, no_progress_deadline_elapsed);",
        "elapsed >= progress_deadline_elapsed",
        "elapsed >= absolute_ceiling_ticks",
        "crate::arch_impl::aarch64::timer::elapsed_ticks(now, gate_started_at)",
        "matches!(failure, WaitFailureKind::NoProgress) && late_true",
        "crate::arch_impl::aarch64::timer::elapsed_ticks(now, last_re_kick)",
        "record_exit_kick_gate_watchdog_heartbeat();",
        "if elapsed >= no_progress_ticks",
        "let late_condition = condition_value();",
        "struct WaitEvidence<'a>",
        "fn print_wait_evidence(evidence: WaitEvidence<'_>)",
        "cause={} elapsed_ms={} window_budget_ms={}",
        "worker_1_progress_start={}",
        "worker_1_progress_final={}",
        "worker_2_progress_start={}",
        "worker_2_progress_final={}",
        "worker_3_progress_start={}",
        "worker_3_progress_final={}",
        "ticks_to_milliseconds(progress_deadline_elapsed, counter_frequency_hz)",
        "WaitFailureKind::AbsoluteCeiling => ABSOLUTE_WAIT_CEILING_MILLISECONDS",
        "WaitFailureKind::GateCeiling => GATE_CEILING_MILLISECONDS",
        "| WaitFailureKind::JoinFailed => 0",
        "last_advance_ms_ago={}",
        "breadcrumb=1 elapsed_ms={}",
        "WaitProgress::work(publisher_a_progress.load(Ordering::Acquire))",
        "WaitProgress::work(publisher_b_progress.load(Ordering::Acquire))",
        "WaitProgress::workers(",
        "let storm_publisher_a_progress =",
        "let storm_publisher_b_progress =",
        "let storm_observer_progress =",
        "exit: kthread_exit_progress_for_test(tid)",
        "WaitFailureKind::ProgressUnavailable",
        "struct StormAbortGuard",
        "abort: AtomicBool",
        "self.accounting.abort.store(true, Ordering::Release);",
        "exit-kick reservation-loss publisher CPU is not online",
        "exit-kick storm requires four online CPUs",
        "storm publisher A progress/exit stalled; a worker CPU (1/2/3) is unresponsive",
        "storm publisher B progress/exit stalled; a worker CPU (1/2/3) is unresponsive",
        "storm observer progress/exit stalled; a worker CPU (1/2/3) is unresponsive",
    ] {
        assert!(
            gate.split_whitespace().collect::<Vec<_>>().join(" ").contains(required),
            "missing exit-kick bound: {required}"
        );
    }
    assert!(!gate.contains("HANDSHAKE_SPIN_CAP"));
    assert!(!gate.contains("progress_rearmed"));
    assert!(!gate.contains("governing_window_ticks"));
    assert!(!gate.contains("TIMER_TICK_COUNT"));
    assert!(!gate.contains("WHOLE_GATE_BUDGET"));
    assert!(!gate.contains(".wrapping_sub("));
    assert_eq!(
        gate.matches("record_exit_kick_gate_watchdog_heartbeat();")
            .count(),
        5,
        "the soft-lockup heartbeat must cover gate entry and both wait loops entry/re-kick"
    );
    assert!(!gate.contains("let storm_progress ="));
    assert_eq!(
        gate.matches("&worker_cpus").count(),
        4,
        "workers_ready and all three storm joins must kick every worker CPU"
    );
    assert!(gate.contains("if let Err((failure, target)) = spin_with_resched_workers(\n        \"workers_ready\""));
    let worker_wait = function_body(gate, "spin_with_resched_workers");
    // Mutation proof: replacing this indexed update with advanced_from plus a
    // shared timestamp must fail here, even though the evidence still has 3 counters.
    for required in [
        "let mut last_advance = [wait_start; 3];",
        "for target in 0..3",
        "progress_current.workers[target] > last_progress.workers[target]",
        "last_progress.workers[target] = progress_current.workers[target];",
        "last_advance[target] = now;",
        "elapsed_ticks(last_advance[target], wait_start,)",
        "!target_complete(target, progress_current.workers[target])",
        "elapsed >= target_deadline",
        "stalled_target = Some(target);",
        "stalled_target.map(|i| workers[i].0)",
    ] {
        assert!(worker_wait.split_whitespace().collect::<String>().contains(&required.split_whitespace().collect::<String>()), "missing per-worker window: {required}");
    }
    assert!(!worker_wait.contains("advanced_from("));
    assert!(!worker_wait.contains("last_advance.fill("));
    for message in [
        "exit_kick_gate: workers_ready never reached 3, worker 1 (publisher A, CPU 1) made no progress",
        "exit_kick_gate: workers_ready never reached 3, worker 2 (publisher B, CPU 2) made no progress",
        "exit_kick_gate: workers_ready never reached 3, worker 3 (observer, CPU 3) made no progress",
    ] {
        assert!(gate.contains(message));
    }
    assert!(!gate.contains("workers_ready never reached 3, a worker CPU (1/2/3) is unresponsive"));
    let fixture = function_body(&provider, "exit_kick_worker_window_isolation_test");
    // Keep the real old control and new mechanism identical, not two simulations.
    for helper in ["spin_with_resched", "spin_with_resched_workers", "join_with_resched", "print_wait_evidence"] {
        let code_lines = |body: &str| body.lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(code_lines(function_body(gate, helper)), code_lines(function_body(fixture, helper)), "fixture drift: {helper}");
    }
    for required in [
        "before_union_worker_1", "after_worker_1", "after_worker_2", "after_worker_3",
        "exit_kick_worker_isolation: worker 1 made no progress",
        "exit_kick_worker_isolation: worker 2 made no progress",
        "exit_kick_worker_isolation: worker 3 made no progress",
        "healthy_baseline=PASS", "WaitFailureKind::AbsoluteCeiling, None",
        "WaitFailureKind::NoProgress, Some(name)", "name == names[frozen]",
        "elapsed_ms < FIRST_PROGRESS_WINDOW_MILLISECONDS",
        "elapsed_ms > FIRST_PROGRESS_WINDOW_MILLISECONDS + NO_PROGRESS_WINDOW_MILLISECONDS",
        "elapsed_ms < ABSOLUTE_WAIT_CEILING_MILLISECONDS",
        "final_progress[frozen] != 1", "final_progress[i] <= 2",
        "struct StormAbortGuard", "core::mem::drop(abort_guard);", "joined != 3",
    ] {
        assert!(fixture.split_whitespace().collect::<Vec<_>>().join(" ").contains(required), "missing isolation fixture proof: {required}");
    }
    let strict = repo_text("docker/qemu/run-aarch64-boot-test-strict.sh");
    assert!(strict.contains("BREENIX_STRICT_TIMEOUT_SECONDS:-90"));
    assert!(strict.contains("BREENIX_STRICT_POLL_ITERATIONS:-60"));
    let registry = repo_text("kernel/src/test_framework/registry.rs");
    let registration = registry.find("name: \"exit_kick_worker_window_isolation\"").expect("isolation registry entry");
    assert!(registry[..registration].trim_end().ends_with("#[cfg(target_arch = \"aarch64\")]\n    TestDef {"));
    let registration = &registry[registration..registry[registration..].find("},").unwrap() + registration];
    for required in ["exit_kick_worker_window_isolation_test", "Arch::Aarch64", "TestStage::PostScheduler", "timeout_ms: 90000"] {
        assert!(registration.contains(required));
    }
    let storm_union_start = gate.find("\"workers_ready\"").expect("workers_ready wait");
    let storm_union_end = gate[storm_union_start..]
        .find("accounting.start.store(true, Ordering::Release);")
        .map(|end| storm_union_start + end)
        .expect("workers_ready wait terminator");
    let storm_union = &gate[storm_union_start..storm_union_end];
    for counter in [
        "publisher_a_progress",
        "publisher_b_progress",
        "observer_progress",
    ] {
        assert!(
            storm_union.contains(counter),
            "workers_ready dependency union lost {counter}"
        );
    }
    // W-1 fix pin (#522 review): the aggregate `workers_ready` condition
    // and each worker's `target_complete` completeness check must derive
    // from the SAME write -- a shared per-worker readiness bitmask -- so a
    // worker cannot be marked complete before it has actually contributed
    // to the aggregate. Before the fix, target_complete tested each
    // worker's own progress counter (`progress != 0`), which goes nonzero
    // one store before workers_ready was bumped for that worker; a CPU
    // freezing in that gap was permanently excluded from NoProgress
    // attribution. Mutation proof: reverting target_complete to
    // `|_, progress| progress != 0` must redden this test.
    assert!(
        storm_union.split_whitespace().collect::<String>().contains("workers_ready_bits.load(Ordering::Acquire).count_ones()asu64"),
        "workers_ready's aggregate condition must read the shared readiness bitmask"
    );
    assert!(
        storm_union.contains("workers_ready_bits.load(Ordering::Acquire) & (1 << target) != 0"),
        "workers_ready's per-worker completeness check must test the same bitmask, not raw progress"
    );
    assert!(
        !storm_union.contains("progress != 0"),
        "workers_ready target_complete regressed to the vacuous nonzero-progress heuristic (#522 W-1)"
    );
    assert_eq!(
        gate.split_whitespace().collect::<String>().matches("workers_ready_bits.fetch_or(").count(),
        2,
        "publisher and observer readiness publication must each set their own bit exactly once"
    );
    assert!(
        !gate.contains("workers_ready.fetch_add("),
        "the pre-fix per-worker counter increment on workers_ready must not reappear"
    );
    for bit in ["WORKER_BIT_A", "WORKER_BIT_B", "WORKER_BIT_OBSERVER"] {
        assert!(gate.contains(bit), "missing readiness bit constant {bit}");
    }
    for (progress_source, counter) in [
        ("storm_publisher_a_progress", "publisher_a_progress"),
        ("storm_publisher_b_progress", "publisher_b_progress"),
        ("storm_observer_progress", "observer_progress"),
    ] {
        let declaration = gate
            .find(&format!("let {progress_source} ="))
            .unwrap_or_else(|| panic!("missing {progress_source} declaration"));
        let body_start = declaration + format!("let {progress_source} =").len();
        let call = gate[body_start..]
            .find(';')
            .map(|end| &gate[body_start..body_start + end])
            .expect("storm progress closure terminator");
        assert!(
            call.contains(counter),
            "{progress_source} must read only its awaited worker's progress"
        );
        for unrelated_counter in [
            "publisher_a_progress",
            "publisher_b_progress",
            "observer_progress",
        ] {
            assert_eq!(
                call.contains(unrelated_counter),
                unrelated_counter == counter,
                "{progress_source} has the wrong worker-progress attribution"
            );
        }
        assert_eq!(
            gate.matches(&format!("&{progress_source}")).count(),
            1,
            "{progress_source} must govern exactly one storm join"
        );
    }
    assert!(
        !gate.contains("while observer_accounting.publishers_done.load(Ordering::Acquire) != 2")
    );
    for required in [
        "let mut publishers_done_seen = 0u64;",
        "if publishers_done > publishers_done_seen",
        "publishers_done - publishers_done_seen",
        "observer_progress",
    ] {
        assert!(
            gate.split_whitespace().collect::<Vec<_>>().join(" ").contains(required),
            "observer progress is not tied to a genuine state transition: {required}"
        );
    }
    let observer_loop_start = gate
        .find("let mut publishers_done_seen = 0u64;")
        .and_then(|start| gate[start..].find("loop {").map(|offset| start + offset))
        .expect("observer publisher-completion loop");
    let observer_loop_end = gate[observer_loop_start..]
        .find(".observer_done")
        .map(|offset| observer_loop_start + offset)
        .expect("observer loop completion publication");
    let observer_loop = &gate[observer_loop_start..observer_loop_end];
    assert_eq!(
        observer_loop.matches(".observer_progress").count(),
        3,
        "observer progress must advance only for a publisher-done transition or one of the two claimed publications"
    );
    for forbidden in [
        "&[worker_cpus[0]]",
        "&[worker_cpus[1]]",
        "&[worker_cpus[2]]",
        "storm publisher A join stuck, CPU 1 unresponsive",
        "storm publisher B join stuck, CPU 2 unresponsive",
        "storm observer join stuck, CPU 3 unresponsive",
    ] {
        assert!(
            !gate.contains(forbidden),
            "storm wait retained a single-CPU dependency: {forbidden}"
        );
    }
    assert_eq!(
        gate.matches("EXIT_KICK_TEST_HOOK_RESERVED.load").count(),
        1,
        "the reservation wait must remain coordinator-owned"
    );

    let failure_message = function_body(gate, "message");
    for required in [
        "Self::NoProgress | Self::AbsoluteCeiling => site_message",
        "Self::GateCeiling =>",
        "exit_kick_gate: gate liveness ceiling exhausted before this wait's condition was observed (not a per-CPU stall)",
        "Self::PhaseOneCeiling =>",
        "exit_kick_gate: Phase-1 test-phase liveness budget exhausted before this wait's condition was observed (not a per-CPU stall)",
        "Self::CounterStall =>",
        "exit_kick_gate: CNTVCT stalled while enforcing wait deadline",
        "Self::CounterUnavailable =>",
        "exit_kick_gate: CNTFRQ unavailable; cannot enforce wait deadline",
        "Self::ProgressUnavailable =>",
        "exit_kick_gate: exit-progress tracking unavailable",
        "Self::JoinFailed =>",
        "exit_kick_gate: kthread join failed after exit observation",
    ] {
        assert!(
            failure_message.contains(required),
            "wait failure message lost cause-specific diagnostic: {required}"
        );
    }
    assert!(!failure_message.contains("let _ = self"));
    assert!(!failure_message.contains("unresponsive"));

    let gate_start_capture = gate
        .find("let gate_started_at = crate::arch_impl::aarch64::timer::rdtsc_serialized();")
        .expect("gate CNTVCT anchor capture");
    let exit_progress_arm = gate
        .find("let _exit_progress_guard = KthreadExitProgressGuard::arm();")
        .expect("exit progress guard arm");
    assert!(
        gate_start_capture < exit_progress_arm,
        "the local gate anchor must be captured before gate work begins"
    );
    assert!(!provider.contains("EXIT_KICK_GATE_STARTED_AT"));
    assert!(!provider.contains("EXIT_KICK_GATE_HAS_STARTED"));

    let gate_ceiling_check = gate
        .find("crate::arch_impl::aarch64::timer::elapsed_ticks(now, gate_started_at)")
        .expect("aggregate gate-ceiling check");
    let absolute_ceiling_check = gate
        .find("elapsed >= absolute_ceiling_ticks")
        .expect("absolute wait-ceiling check");
    let no_progress_check = gate
        .find("elapsed >= progress_deadline_elapsed")
        .expect("no-progress check");
    let counter_stall_check = gate
        .find("iterations % CNTVCT_STALL_SAMPLE_INTERVAL_ITERATIONS == 0")
        .expect("counter-stall sampling");
    let failure_verdict = gate
        .find("if let Some(failure) = failure")
        .expect("failure verdict");
    let periodic_rekick = gate
        .find("crate::arch_impl::aarch64::timer::elapsed_ticks(now, last_re_kick)")
        .expect("periodic reschedule re-kick");
    assert!(
        gate_ceiling_check < absolute_ceiling_check
            && absolute_ceiling_check < no_progress_check
            && no_progress_check < counter_stall_check,
        "real wait deadlines must take precedence over a simultaneous CNTVCT-stall sample"
    );
    assert!(
        failure_verdict < periodic_rekick,
        "a decided failure must return before sending another reschedule SGI"
    );

    let progress_slot = function_body(&provider, "kthread_exit_progress_slot");
    assert!(progress_slot.contains("if current == 0 && !create"));
    assert!(progress_slot.contains("return None;"));
    let progress_guard_arm = function_body(&provider, "arm");
    assert!(!progress_guard_arm.contains("slot.tid.store(0"));
    assert!(!progress_guard_arm.contains("slot.steps.store(0"));
    let progress_watch = function_body(&provider, "watch_kthread_exit_progress_for_test");
    assert!(progress_watch.contains("-> bool"));
    assert!(progress_watch.contains(".is_some()"));
    assert_eq!(
        gate.matches("if !watch_kthread_exit_progress_for_test")
            .count(),
        6,
        "every exit-progress registration must fail explicitly"
    );
    let registration_failures = gate
        .lines()
        .filter(|line| line.contains("exit-progress registration failed"))
        .collect::<Vec<_>>();
    assert_eq!(registration_failures.len(), 5);
    assert!(registration_failures
        .iter()
        .all(|line| !line.contains("unresponsive")));
    let storm_abort_arm = gate
        .find("let mut storm_abort_guard = StormAbortGuard::arm(&accounting);")
        .expect("storm abort guard arm");
    let first_storm_spawn = gate
        .find("let publisher_a = match spawn_publisher")
        .expect("first storm spawn");
    let storm_abort_disarm = gate
        .find("storm_abort_guard.disarm();")
        .expect("storm abort guard disarm");
    let last_storm_join = gate
        .find("storm observer progress/exit stalled")
        .expect("last storm join failure");
    assert!(
        storm_abort_arm < first_storm_spawn && last_storm_join < storm_abort_disarm,
        "storm workers must be released on every coordinator failure before all joins complete"
    );
    assert!(gate.matches("abort.load(Ordering::Acquire)").count() >= 8);

    let exit_progress_reader = function_body(&provider, "kthread_exit_progress_for_test");
    assert!(exit_progress_reader.contains("kthread_exit_progress_slot(tid, false)"));
    assert!(!exit_progress_reader.contains("kthread_exit_progress_slot(tid, true)"));

    let kthread = repo_text("kernel/src/task/kthread.rs");
    let kthread_exit = function_body(&kthread, "kthread_exit");
    assert_eq!(
        kthread_exit
            .matches("record_kthread_exit_stage_for_test")
            .count(),
        4
    );
    assert!(
        kthread_exit
            .rfind("record_kthread_exit_stage_for_test")
            .expect("terminal exit progress bump")
            > kthread_exit
                .find("handle.inner.exited.store(true, Ordering::SeqCst);")
                .expect("exited store"),
        "terminal exit progress must follow the exited store"
    );

    let scheduler = repo_text("kernel/src/task/scheduler.rs");
    let clear_affinity = function_body(&scheduler, "clear_cpu_affinity_for_test");
    assert_eq!(
        clear_affinity
            .matches("record_kthread_exit_stage_for_test")
            .count(),
        2
    );
    assert_eq!(
        clear_affinity
            .matches("#[cfg(target_arch = \"aarch64\")]")
            .count(),
        0,
        "the aarch64-only affinity cleanup does not need nested architecture guards"
    );
    assert!(
        scheduler.contains(
            "#[cfg(all(target_arch = \"aarch64\", feature = \"boot_tests\"))]\n\
             pub(crate) fn clear_cpu_affinity_for_test"
        ),
        "affinity cleanup and both exit-progress records must be compiled only for aarch64 boot tests"
    );

    let main = repo_text("kernel/src/main_aarch64.rs");
    let compact_main: String = main.chars().filter(|ch| !ch.is_whitespace()).collect();
    for required in [
        "#[cfg(feature = \"boot_tests\")]\n            const SMP_ONLINE_NO_PROGRESS_WINDOW_SECONDS: u64 = 10;",
        "#[cfg(not(feature = \"boot_tests\"))]\n            const SMP_ONLINE_NO_PROGRESS_WINDOW_SECONDS: u64 = 2;",
        "#[cfg(feature = \"boot_tests\")]\n            const SMP_ONLINE_ABSOLUTE_CEILING_SECONDS: u64 = 15;",
        "#[cfg(not(feature = \"boot_tests\"))]\n            const SMP_ONLINE_ABSOLUTE_CEILING_SECONDS: u64 = 4;",
    ] {
        assert!(main.contains(required), "missing SMP timeout profile: {required}");
    }
    assert!(main.contains("const SMP_ONLINE_BREADCRUMB_INTERVAL_SECONDS: u64 = 1;"));
    assert!(main.contains("const SMP_ONLINE_STAGE_SAMPLE_INTERVAL_ITERATIONS: u64 = 4_096;"));
    assert!(main
        .contains("const SMP_ONLINE_CNTVCT_STALL_SAMPLE_INTERVAL_ITERATIONS: u64 = 10_000_000;"));
    assert!(main.contains("let no_progress_ticks ="));
    assert!(main
        .contains("counter_frequency_hz.saturating_mul(SMP_ONLINE_NO_PROGRESS_WINDOW_SECONDS);"));
    assert!(main.contains("let absolute_ceiling_ticks ="));
    assert!(
        main.contains("counter_frequency_hz.saturating_mul(SMP_ONLINE_ABSOLUTE_CEILING_SECONDS);")
    );
    assert!(compact_main.contains(
        "letcurrent_bringup_progress=kernel::arch_impl::aarch64::smp::bringup_progress();"
    ));
    assert!(main.contains("if current_online > last_online"));
    assert!(compact_main.contains(
        "ifcurrent_online>last_online{last_online=current_online;last_advance=now;}elseifiterations%SMP_ONLINE_STAGE_SAMPLE_INTERVAL_ITERATIONS==0{letcurrent_bringup_progress="
    ));
    assert!(main.contains("current_bringup_progress > last_bringup_progress"));
    assert!(main.contains("last_advance = now;"));
    assert!(compact_main
        .contains("letprogress_at_verdict=kernel::arch_impl::aarch64::smp::bringup_progress();"));
    assert!(compact_main
        .contains("ifonline_at_verdict>last_online||progress_at_verdict>last_bringup_progress"));
    assert!(main.contains("let counter_delta = timer::elapsed_ticks(now, last_counter_sample);"));
    assert!(main.contains("if counter_delta == 0"));
    for deadline in [
        "timer::elapsed_ticks(now, initialization_started_at)",
        "timer::elapsed_ticks(now, start)",
        "timer::elapsed_ticks(now, last_advance)",
        "timer::elapsed_ticks(now, last_breadcrumb)",
    ] {
        assert!(
            main.contains(deadline),
            "missing forward-only SMP delta: {deadline}"
        );
    }
    assert!(main.contains("[smp] CNTVCT stalled"));
    assert!(main.contains("[smp] still waiting, {} online"));
    assert!(main.contains("cpu{} stage={} {}"));
    assert!(main.contains("bringup_stage_name(stage_now)"));
    assert!(main.contains("stage_at_start={} stage_advanced={}"));
    assert!(main.contains("[smp] Timeout waiting for CPUs: absolute ceiling"));
    assert!(main.contains("last_psci_return_code(cpu)"));
    assert!(main.contains("psci_return_code_name(last_psci)"));
    assert!(main.contains("iterations = iterations.wrapping_add(1);"));
    assert!(!main.contains("iterations = iterations.saturating_add(1);"));
    assert!(main.contains("PSCI CPU_ON success (raw_status={})"));

    let smp = repo_text("kernel/src/arch_impl/aarch64/smp.rs");
    assert!(smp.contains("const PSCI_CPU_ON_MAX_ATTEMPTS: usize = 4;"));
    for required in [
        "const PSCI_RETURN_NOT_SUPPORTED: i64 = -1;",
        "const PSCI_RETURN_INVALID_PARAMS: i64 = -2;",
        "const PSCI_RETURN_DENIED: i64 = -3;",
        "const PSCI_RETURN_INTERNAL_FAILURE: i64 = -6;",
        "const PSCI_RETURN_NOT_PRESENT: i64 = -7;",
        "matches!(ret, PSCI_RETURN_DENIED | PSCI_RETURN_INTERNAL_FAILURE)",
        "let attempt_retryable = psci_cpu_on_failure_is_transient(hvc64_ret)",
        "hvc32_ret.is_some_and(psci_cpu_on_failure_is_transient)",
        "|| attempt + 1 == PSCI_CPU_ON_MAX_ATTEMPTS",
    ] {
        assert!(
            smp.contains(required),
            "missing PSCI retry invariant: {required}"
        );
    }
    assert!(smp.contains("PSCI_CPU_ON_BACKOFF_ITERATION_CAP"));
    let retry_backoff = function_body(&smp, "psci_cpu_on_retry_backoff");
    assert!(retry_backoff.contains("super::timer::elapsed_ticks("));
    assert!(!retry_backoff.contains("wrapping_sub"));
    assert!(smp.contains("LAST_PSCI_RETURN_CODE[cpu_id].store(ret, Ordering::Release);"));
    let release_cpu = function_body(&smp, "release_cpu");
    let reset_last_status = release_cpu
        .find("LAST_PSCI_RETURN_CODE[cpu_id].store(PSCI_RETURN_NOT_ATTEMPTED")
        .expect("per-call PSCI diagnostic reset");
    let cpu_zero_reject = release_cpu.find("if cpu_id == 0").expect("CPU 0 rejection");
    assert!(reset_last_status < cpu_zero_reject);
    assert!(release_cpu.contains(
        "LAST_PSCI_RETURN_CODE[cpu_id].store(PSCI_RETURN_INVALID_PARAMS, Ordering::Release);"
    ));
    let last_psci_return_code = function_body(&smp, "last_psci_return_code");
    assert!(last_psci_return_code.contains(".unwrap_or(PSCI_RETURN_INVALID_PARAMS)"));
    let psci_return_code_name = function_body(&smp, "psci_return_code_name");
    assert!(psci_return_code_name.contains("PSCI_RETURN_NOT_ATTEMPTED => \"not-attempted\""));
    assert!(smp.contains("SMC would trap to EL2 and may fault."));
    let accepted = function_body(&smp, "psci_cpu_on_was_accepted");
    assert!(accepted.contains("PSCI_RETURN_SUCCESS | PSCI_RETURN_ON_PENDING"));
    assert!(!accepted.contains("PSCI_RETURN_ALREADY_ON"));
    assert!(smp.contains("PSCI claimed ALREADY_ON"));
    assert!(smp.contains("CPU is not online"));
    assert!(smp.contains("`ALREADY_ON` is accepted only"));
    assert!(release_cpu.contains("ret == PSCI_RETURN_ALREADY_ON && is_cpu_online(cpu_id)"));
    assert!(smp.contains("[`last_psci_return_code()`]"));
    assert!(smp.contains("PSCI CPU_ON accepted after {} attempts (raw_status={})"));
    assert!(smp.contains("attempt {}/{}: HVC64 failed"));
    assert!(smp.contains("PSCI CPU_ON failed for CPU {} after {} attempts"));
    assert!(!smp.contains("fn psci_cpu_on_smc"));
    assert!(!smp.contains("pub const CNTVCT_FALLBACK_FREQUENCY_HZ"));
    let timer = repo_text("kernel/src/arch_impl/aarch64/timer.rs");
    assert!(timer.contains("pub const BOOT_COUNTER_FALLBACK_FREQUENCY_HZ: u64 = 1_000_000;"));
    let milliseconds_to_ticks = function_body(&timer, "milliseconds_to_ticks");
    assert!(milliseconds_to_ticks.contains("frequency_hz.saturating_mul(milliseconds)"));
    assert!(milliseconds_to_ticks.contains("/ 1_000"));
    let elapsed_ticks = function_body(&timer, "elapsed_ticks");
    assert!(elapsed_ticks.contains("now.checked_sub(start).unwrap_or(0)"));
    assert!(provider.contains("crate::arch_impl::aarch64::timer::milliseconds_to_ticks("));
    assert!(compact_main.contains(
        "timer::milliseconds_to_ticks(counter_frequency_hz,kernel::test_framework::INITIALIZATION_WATCHDOG_BUDGET_MILLISECONDS,)"
    ));

    let timer_interrupt = repo_text("kernel/src/arch_impl/aarch64/timer_interrupt.rs");
    assert!(timer_interrupt.contains("static EXIT_KICK_GATE_WATCHDOG_HEARTBEAT: AtomicU64"));
    let heartbeat = function_body(&timer_interrupt, "record_exit_kick_gate_watchdog_heartbeat");
    assert!(heartbeat.contains("fetch_add(1, Ordering::Relaxed)"));
    let soft_lockup = function_body(&timer_interrupt, "check_soft_lockup");
    assert!(soft_lockup.contains("exit_kick_gate_heartbeat_progressed"));
    assert!(soft_lockup
        .contains("ctx_progressed || syscall_progressed || exit_kick_gate_heartbeat_progressed"));
    assert!(smp.contains("super::timer::BOOT_COUNTER_FALLBACK_FREQUENCY_HZ"));
    assert!(main.contains("kernel::arch_impl::aarch64::timer::BOOT_COUNTER_FALLBACK_FREQUENCY_HZ"));
    assert!(smp.contains("#[repr(C, align(64))]"));
    assert!(smp.contains("struct CpuBringupStage"));
    assert!(smp.contains("_padding: [u8; 60]"));
    assert!(smp.contains("core::mem::size_of::<CpuBringupStage>() == 64"));
    assert!(smp.contains("core::mem::align_of::<CpuBringupStage>() == 64"));
    assert!(smp.contains("static CPU_BRINGUP_STAGE: [CpuBringupStage; MAX_CPUS]"));
    assert!(smp.contains("[const { CpuBringupStage::new() }; MAX_CPUS]"));
    assert!(smp.contains("pub fn bringup_stage_of(cpu_id: usize) -> u32"));
    assert!(smp.contains("pub fn bringup_stage_name(stage: u32) -> &'static str"));
    assert!(smp.contains("pub fn bringup_progress() -> u64"));
    for stage_constant in [
        "const BRINGUP_STAGE_ALLOCATING_IDLE_THREAD: u32 = 9;",
        "const BRINGUP_STAGE_IDLE_THREAD_ALLOCATED: u32 = 10;",
        "const BRINGUP_STAGE_REGISTERING_IDLE_THREAD: u32 = 11;",
        "const BRINGUP_STAGE_IDLE_THREAD_REGISTERED: u32 = 12;",
        "const BRINGUP_STAGE_INTERRUPT_HANDOFF_READY: u32 = 13;",
        "const BRINGUP_STAGE_ONLINE: u32 = 14;",
    ] {
        assert!(smp.contains(stage_constant));
    }
    assert!(smp.contains("BRINGUP_STAGE_INTERRUPT_HANDOFF_READY => \"interrupt-handoff-ready\""));

    let stage_setter = function_body(&smp, "set_bringup_stage");
    assert!(stage_setter.contains("CPU_BRINGUP_STAGE.get(cpu_id)"));
    assert_eq!(stage_setter.matches(".store(").count(), 1);
    assert!(stage_setter.contains("cpu_stage.value.store(stage, Ordering::Release);"));

    let bringup_progress = function_body(&smp, "bringup_progress");
    assert!(bringup_progress.contains("CPU_BRINGUP_STAGE"));
    assert!(bringup_progress.contains("stage.value.load(Ordering::Acquire)"));
    assert!(bringup_progress.contains(".sum()"));

    let secondary_entry = function_body(&smp, "secondary_cpu_entry_rust");
    assert_eq!(secondary_entry.matches("set_bringup_stage(").count(), 10);
    let interrupt_handoff_ready = secondary_entry
        .find("BRINGUP_STAGE_INTERRUPT_HANDOFF_READY")
        .expect("secondary interrupt-handoff-ready stage");
    let online_stage = secondary_entry
        .find("set_bringup_stage(cpu_id as usize, BRINGUP_STAGE_ONLINE);")
        .expect("secondary online stage publication");
    // The count is the one word that says which CPUs are online.
    let online_count = secondary_entry.find("join();").expect("secondary online-count publication");
    assert!(function_body(&smp, "join").contains("CPUS_ONLINE.fetch_add(1, Ordering::Release);"));
    assert!(function_body(&smp, "is_cpu_online").contains("cpus_online()"));
    let interrupt_enable = secondary_entry
        .find("super::cpu::enable_interrupts();")
        .expect("secondary interrupt enable");
    assert!(
        interrupt_handoff_ready < online_stage
            && online_stage < online_count
            && online_count < interrupt_enable,
        "secondary readiness and online state must be published before a pending IRQ can schedule away the bootstrap continuation"
    );
    assert!(
        !secondary_entry[interrupt_enable..].contains("set_bringup_stage("),
        "no bring-up stage may depend on returning from the first unmasked IRQ"
    );

    let create_idle = function_body(&smp, "create_and_register_idle_thread");
    assert_eq!(create_idle.matches("set_bringup_stage(").count(), 4);
    let allocating = create_idle
        .find("set_bringup_stage(cpu_id, BRINGUP_STAGE_ALLOCATING_IDLE_THREAD);")
        .expect("idle-thread allocation entry stage");
    let allocation = create_idle
        .find("let mut idle_task = alloc::boxed::Box::try_new(idle)")
        .expect("idle-thread allocation");
    let allocated = create_idle
        .find("set_bringup_stage(cpu_id, BRINGUP_STAGE_IDLE_THREAD_ALLOCATED);")
        .expect("idle-thread allocation completion stage");
    assert!(allocating < allocation && allocation < allocated);

    let registering = create_idle
        .find("set_bringup_stage(cpu_id, BRINGUP_STAGE_REGISTERING_IDLE_THREAD);")
        .expect("idle-thread scheduler registration entry stage");
    let registration = create_idle
        .find("crate::task::scheduler::register_cpu_idle_thread(cpu_id, idle_task);")
        .expect("idle-thread scheduler registration");
    let registered = create_idle
        .find("set_bringup_stage(cpu_id, BRINGUP_STAGE_IDLE_THREAD_REGISTERED);")
        .expect("idle-thread scheduler registration completion stage");
    assert!(registering < registration && registration < registered);
}

#[test]
fn deliberately_broken_variants_fail_the_ratchet() {
    let sources = rust_sources_below("kernel/src");

    fn replace_nth(haystack: &str, needle: &str, replacement: &str, n: usize) -> String {
        let mut start = 0;
        for _ in 0..n {
            let at = haystack[start..].find(needle).expect("occurrence") + start;
            start = at + needle.len();
        }
        let at = haystack[start..].find(needle).expect("occurrence") + start;
        let mut out = String::from(&haystack[..at]);
        out.push_str(replacement);
        out.push_str(&haystack[at + needle.len()..]);
        out
    }

    let report_vacuity = |label: &str, result: Result<(), Vec<String>>| {
        let failures = result.expect_err("deliberately broken futex variant unexpectedly passed");
        eprintln!("vacuity check {label}: {}", failures.join(" | "));
    };

    // Moving an expected-value comparison before the checked prepare call must be rejected,
    // proving the atomicity ratchet is sensitive to the original lost-wake regression shape.
    let futex = source(&sources, "kernel/src/syscall/futex.rs");
    let broken_atomicity = futex.replacen(
        "let mut value_matches = false;",
        "let mut value_matches = false; let broken_comparison = expected_val == 0;",
        1,
    );
    assert_ne!(broken_atomicity, futex, "the atomicity mutation must change futex.rs");
    report_vacuity(
        "check/enqueue atomicity",
        validate_futex_wait_atomicity(&with_replaced_source(
            &sources,
            "kernel/src/syscall/futex.rs",
            broken_atomicity,
        )),
    );

    // Replacing the queue-head value with a bare vector must be rejected, proving the
    // declaration shape cannot silently reintroduce an unsynchronised waiter list.
    let broken_queue_type = futex.replacen(
        "static FUTEX_QUEUES: Mutex<FutexTable>",
        "static FUTEX_QUEUES: Mutex<BTreeMap<FutexKey, Vec<u64>>>",
        1,
    );
    assert_ne!(broken_queue_type, futex, "the queue-type mutation must change futex.rs");
    report_vacuity(
        "queue value type",
        validate_futex_queue_value_type(&with_replaced_source(
            &sources,
            "kernel/src/syscall/futex.rs",
            broken_queue_type,
        )),
    );

    // Removing the futex wait loop's preempt enable must be rejected, proving the derived
    // sleeping-function census does not pass merely because a loop and publication call exist.
    let broken_preempt = futex
        .replace("crate::per_cpu_aarch64::preemption_release();", "")
        .replace("crate::per_cpu::preemption_release();", "");
    let broken_preempt_sources = with_replaced_source(
        &sources,
        "kernel/src/syscall/futex.rs",
        broken_preempt,
    );
    let mut broken_sleeping_sources = rust_sources_below("kernel/src/syscall").clone();
    broken_sleeping_sources.push((
        "kernel/src/task/waitqueue.rs".to_owned(),
        source(&sources, "kernel/src/task/waitqueue.rs").to_owned(),
    ));
    broken_sleeping_sources.sort_by(|left, right| left.0.cmp(&right.0));
    let broken_sleeping_sources = broken_sleeping_sources
        .into_iter()
        .map(|(path, contents)| {
            if path == "kernel/src/syscall/futex.rs" {
                (
                    path,
                    source(&broken_preempt_sources, "kernel/src/syscall/futex.rs").to_owned(),
                )
            } else {
                (path, contents)
            }
        })
        .collect::<Vec<_>>();
    report_vacuity(
        "sleeping preempt discipline",
        validate_sleeping_preempt_discipline(&broken_sleeping_sources),
    );

    // Inserting a manager acquisition between group lookup and map locking must be rejected,
    // proving the lock-order ratchet catches the deadlock-prone inversion directly.
    let broken_lock_order = futex.replacen(
        "with_table(|table| table.wake(key, max_wake, bitset))",
        "with_table(|table| { let _manager = crate::process::manager(); table.wake(key, max_wake, bitset) })",
        1,
    );
    assert_ne!(broken_lock_order, futex, "the lock-order mutation must change futex.rs");
    report_vacuity(
        "futex lock order",
        validate_futex_lock_order(&with_replaced_source(
            &sources,
            "kernel/src/syscall/futex.rs",
            broken_lock_order,
        )),
    );

    // Adding a logger call to futex_wake must be rejected, proving the wait/wake path remains
    // free of timing-changing output and logger-lock reentrancy.
    let broken_logging = futex.replacen(
        "    if uaddr == 0 || uaddr % 4 != 0 {",
        "    log::debug!(\"broken futex path\");\n\n    if uaddr == 0 || uaddr % 4 != 0 {",
        1,
    );
    report_vacuity(
        "wait/wake logging discipline",
        validate_futex_wait_wake_logging(&with_replaced_source(
            &sources,
            "kernel/src/syscall/futex.rs",
            broken_logging,
        )),
    );

    // Removing the oracle's exact prefix must be rejected, proving a gate cannot silently
    // lose the load-bearing self-check while retaining only unrelated boot markers.
    let broken_oracle = source(&sources, "kernel/src/syscall/futex_oracle.rs").replacen(
        "[FUTEX_HANDOFF_ORACLE:{}:",
        "[FUTEX_HANDOFF_ORACLE_REMOVED:{}:",
        1,
    );
    report_vacuity(
        "oracle marker and gate pins",
        validate_futex_oracle_marker_and_gate_pins(&with_replaced_source(
            &sources,
            "kernel/src/syscall/futex_oracle.rs",
            broken_oracle,
        )),
    );

    // #627: reverting record_arm to stamp its own fresh clock read into STAGE3_ARM_NS
    // (the pre-fix shape) instead of the base_ns anchor futex.rs hands it must be
    // rejected -- that is the regression that understated stage3's elapsed time and
    // made stage3_elapsed_ok read 0 on waits that were never actually short.
    // claim-lint:ok: #627 -- this is the mutation leg itself; report_vacuity below
    // asserts validate_futex_oracle_record_arm_anchor rejects it.
    let broken_arm_anchor = source(&sources, "kernel/src/syscall/futex_oracle.rs").replacen(
        "STAGE3_ARM_NS.store(base_ns, Ordering::Release);",
        "STAGE3_ARM_NS.store(started_at, Ordering::Release);",
        1,
    );
    report_vacuity(
        "record_arm base_ns anchor",
        validate_futex_oracle_record_arm_anchor(&with_replaced_source(
            &sources,
            "kernel/src/syscall/futex_oracle.rs",
            broken_arm_anchor,
        )),
    );

    let driver = repo_text("userspace/programs/src/futex_handoff_oracle.rs");
    let gate = repo_text("docker/qemu/run-aarch64-prod-profile-boot-test.sh");

    // Removing a handoff-stage timeout must be rejected, proving every wait remains bounded
    // even if the driver and boot_tests-only seam drift after the handshake.
    let broken_untimed_driver = driver.replacen(
        "let stage1 = futex(word0, FUTEX_WAIT, 42, backstop_ptr, STAGE1);",
        "let stage1 = futex(word0, FUTEX_WAIT, 42, 0, STAGE1);",
        1,
    );
    report_vacuity(
        "futex driver untimed handoff stage",
        validate_futex_driver_self_limiting_and_prod_gate(
            &broken_untimed_driver,
            &gate,
            &sources,
        ),
    );

    // Removing the handshake guard's exit must be rejected, proving an unarmed kernel cannot
    // reach the later waits after its probe times out.
    let broken_handshake_exit = driver.replacen("            process::exit(0);", "", 1);
    report_vacuity(
        "futex driver seam-absent exit",
        validate_futex_driver_self_limiting_and_prod_gate(
            &broken_handshake_exit,
            &gate,
            &sources,
        ),
    );

    // Adding boot_tests to the build must be rejected, proving the negative control continues
    // to exercise the featureless profile shipped to production.
    let broken_prod_profile = gate.replacen(
        "cargo build --release --target aarch64-breenix-kernel.json",
        "cargo build --release --features boot_tests --target aarch64-breenix-kernel.json",
        1,
    );
    report_vacuity(
        "production gate armed build profile",
        validate_futex_driver_self_limiting_and_prod_gate(
            &driver,
            &broken_prod_profile,
            &sources,
        ),
    );

    // Renaming the sshd accept pin must be rejected, proving a driver exit alone cannot make
    // the production-profile boot gate pass before init reaches the service.
    let broken_sshd_pin = gate.replacen(
        "SSHD_LITERAL='sshd: listening'",
        "SSHD_LITERAL='sshd: listening_REMOVED'",
        1,
    );
    report_vacuity(
        "production gate sshd accept pin",
        validate_futex_driver_self_limiting_and_prod_gate(
            &driver,
            &broken_sshd_pin,
            &sources,
        ),
    );

    let broken_exit = with_synthetic_source(
        &sources,
        "kernel/src/synthetic_exit.rs",
        "fn rogue_exit(pm: &mut ProcessManager, pid: ProcessId) { pm.exit_process(pid, 0); }",
    );
    assert!(validate_exit_process_entry_points(&broken_exit).is_err());

    let aarch64_exit = source(
        &sources,
        "kernel/src/arch_impl/aarch64/syscall_entry.rs",
    );
    let raw_clear = aarch64_exit.replacen(
        "let _ = crate::syscall::userptr::copy_to_user(tid_addr as *mut u32, &zero);",
        "unsafe { core::ptr::write_volatile(tid_addr as *mut u32, zero); }",
        1,
    );
    let raw_clear = with_replaced_source(
        &sources,
        "kernel/src/arch_impl/aarch64/syscall_entry.rs",
        raw_clear,
    );
    assert!(validate_clear_child_tid_exit_paths(&raw_clear).is_err());

    let broken_by_pid = with_synthetic_source(
        &sources,
        "kernel/src/synthetic_by_pid.rs",
        "fn rogue_exit(pid: ProcessId) { exit_process_by_pid(pid, 0); }",
    );
    assert!(validate_exit_process_entry_points(&broken_by_pid).is_err());

    let broken_test_helper = with_synthetic_source(
        &sources,
        "kernel/src/synthetic_test_helper.rs",
        "fn rogue_test_exit(pid: ProcessId) { exit_process_for_teardown_test(pid, 0); }",
    );
    assert!(validate_exit_process_entry_points(&broken_test_helper).is_err());

    let broken_enqueue = with_synthetic_source(
        &sources,
        "kernel/src/synthetic_enqueue.rs",
        "fn rogue_enqueue(reclaim: DeferredProcessReclaim) { enqueue_process_reclaim(reclaim); }",
    );
    assert!(validate_reclaim_enqueue_callers(&broken_enqueue).is_err());

    let broken_blocking = with_synthetic_source(
        &sources,
        "kernel/src/task/synthetic_blocking.rs",
        "pub fn block_current() {}",
    );
    assert!(validate_blocking_primitives(&broken_blocking).is_err());

    let broken_blocking_family = with_synthetic_source(
        &sources,
        "kernel/src/task/synthetic_blocking_family.rs",
        "pub fn block_current_probe(saved_regs: [u64; 32]) { let _ = saved_regs; }",
    );
    assert!(validate_blocking_primitives(&broken_blocking_family).is_err());

    // A `pub(crate)` family member must be visible to the census. Until the
    // visibility filter was dropped this probe was invisible, which is how
    // `WaitQueue::begin_wait_if` stayed out of the inventory.
    let broken_pub_crate_blocking = with_synthetic_source(
        &sources,
        "kernel/src/task/synthetic_pub_crate_blocking.rs",
        "pub(crate) fn block_current_probe() {}",
    );
    assert!(validate_blocking_primitives(&broken_pub_crate_blocking).is_err());

    // A direct blocked-state publication in a new file, under a name outside the
    // family, must move census A *and* fail the derived family rule.
    let broken_blocked_publication = with_synthetic_source(
        &sources,
        "kernel/src/task/synthetic_blocked_publication.rs",
        "pub fn park_probe(thread: &mut Thread) { thread.state = ThreadState::Blocked; }",
    );
    assert!(validate_blocked_state_publications(&broken_blocked_publication).is_err());
    assert!(validate_blocked_state_publication_family(&broken_blocked_publication).is_err());

    // The derived rule is the naming rule, not "any new write": the same
    // publication inside a family-named item passes it while still moving census
    // A. Without this control the family rule could be vacuously satisfied by
    // census A's own strictness.
    let family_named_publication = with_synthetic_source(
        &sources,
        "kernel/src/task/synthetic_family_publication.rs",
        "pub fn block_current_probe(thread: &mut Thread) { thread.state = ThreadState::Blocked; }",
    );
    assert!(validate_blocked_state_publications(&family_named_publication).is_err());
    assert!(validate_blocked_state_publication_family(&family_named_publication).is_ok());

    // PR #648 review, F2: `#[cfg(not(test))]` is PRODUCTION code — it compiles
    // in exactly when `test` is off. The old exemption substring-tested the cfg
    // for `test`, so this probe moved census A and the derived family rule
    // stayed silent; the class rule that exists to see the class was the one
    // that could not. Every negated and mixed shape below is production and
    // must fire the rule.
    for cfg in [
        "#[cfg(not(test))]",
        "#[cfg(all(not(test), target_arch = \"aarch64\"))]",
        "#[cfg(all(feature = \"btrt\", not(feature = \"testing\")))]",
        "#[cfg(any(test, target_arch = \"aarch64\"))]",
        "#[cfg(feature = \"boot_tests\")]",
    ] {
        let production_publication = with_synthetic_source(
            &sources,
            "kernel/src/task/synthetic_cfg_production_publication.rs",
            &format!(
                "{cfg}\npub fn park_probe(thread: &mut Thread) {{ thread.state = ThreadState::Blocked; }}"
            ),
        );
        assert!(
            validate_blocked_state_publications(&production_publication).is_err(),
            "{cfg} publication must move census A"
        );
        assert!(
            validate_blocked_state_publication_family(&production_publication).is_err(),
            "{cfg} is production configuration and must fire the derived family rule"
        );
    }

    // …and the exemption itself is preserved: a genuine host-test fixture, under
    // either spelling that can only compile with `test` enabled, still moves
    // census A and still does not fire the naming rule.
    for cfg in [
        "#[cfg(test)]",
        "#[cfg(all(test, target_arch = \"x86_64\"))]",
    ] {
        let fixture_publication = with_synthetic_source(
            &sources,
            "kernel/src/task/synthetic_cfg_fixture_publication.rs",
            &format!(
                "{cfg}\npub fn park_probe(thread: &mut Thread) {{ thread.state = ThreadState::Blocked; }}"
            ),
        );
        assert!(
            validate_blocked_state_publications(&fixture_publication).is_err(),
            "{cfg} publication must still move census A"
        );
        assert!(
            validate_blocked_state_publication_family(&fixture_publication).is_ok(),
            "{cfg} is a host-test fixture and must stay exempt from the naming rule"
        );
    }

    // #647, primitive side: a production publication that does not depart the
    // thread it blocks fires the departure rule, and the same publication with
    // the family's scrub does not. Both arms matter — without the second, the
    // rule could be failing for a reason unrelated to the departure.
    let undeparted_publication = with_synthetic_source(
        &sources,
        "kernel/src/task/synthetic_undeparted_publication.rs",
        "pub fn park_probe(thread: &mut Thread) { thread.state = ThreadState::Blocked; }",
    );
    assert!(
        validate_blocked_publication_departs_ready_queue(&undeparted_publication).is_err(),
        "a blocked publication with no ready-queue departure must fire the rule"
    );
    for departure in [
        "for q in self.per_cpu_queues.iter_mut() { q.retain(|&id| id != tid); }",
        "self.remove_from_ready_queue(tid);",
    ] {
        let departed_publication = with_synthetic_source(
            &sources,
            "kernel/src/task/synthetic_departed_publication.rs",
            &format!(
                "pub fn park_probe(&mut self, thread: &mut Thread, tid: u64) {{ thread.state = ThreadState::Blocked; {departure} }}"
            ),
        );
        assert!(
            validate_blocked_publication_departs_ready_queue(&departed_publication).is_ok(),
            "a blocked publication that departs the ready queue must satisfy the rule"
        );
    }

    // #647, caller side: a caller that open-codes either post-condition the
    // primitive owns fires the caller rule, however the departure is spelled and
    // wherever in the function it sits. The control arms keep the rule readable:
    // the same caller without the open-coding passes, a dequeue in a function
    // that blocks nothing is not a blocking departure at all, and clearing
    // `blocked_in_syscall` stays a caller's business.
    for open_coding in [
        "sched.block_current(); sched.remove_from_ready_queue(tid);",
        "sched.block_current_in_syscall(); sched.remove_from_ready_queue(tid);",
        "sched.block_current(); for q in sched.per_cpu_queues.iter_mut() { q.retain(|&id| id != tid); }",
        "sched.block_current(); if let Some(thread) = sched.current_thread_mut() { thread.blocked_in_syscall = true; }",
    ] {
        let open_coded_caller = with_synthetic_source(
            &sources,
            "kernel/src/task/synthetic_open_coded_caller.rs",
            &format!("pub fn park(sched: &mut Scheduler, tid: u64) {{ {open_coding} }}"),
        );
        assert!(
            validate_block_family_callers_own_no_departure(&open_coded_caller).is_err(),
            "a caller that open-codes {open_coding} must fire the caller rule"
        );
    }
    for permitted in [
        "pub fn park(sched: &mut Scheduler) { sched.block_current(); }",
        "pub fn reap(sched: &mut Scheduler, tid: u64) { sched.remove_from_ready_queue(tid); }",
        "pub fn resume(sched: &mut Scheduler) { sched.block_current(); if let Some(thread) = sched.current_thread_mut() { thread.blocked_in_syscall = false; } }",
    ] {
        let permitted_caller = with_synthetic_source(
            &sources,
            "kernel/src/task/synthetic_permitted_caller.rs",
            permitted,
        );
        assert!(
            validate_block_family_callers_own_no_departure(&permitted_caller).is_ok(),
            "the caller rule must not fire on {permitted}"
        );
    }

    // #663 M2: the caller rule's own blind spot, demonstrated rather than
    // just described. `reap` here is exactly one of the caller rule's
    // permitted arms above — it holds the dequeue but never calls the
    // blocking family, so the caller rule does not (and structurally cannot)
    // see it as an evasion. The call-site census is a different shape: it
    // does not care whether the enclosing item calls the blocking family, it
    // only cares that `remove_from_ready_queue` is now called from a place
    // census A does not already list, and that alone must redden it.
    let one_hop_indirection = with_synthetic_source(
        &sources,
        "kernel/src/task/synthetic_one_hop_dequeue_helper.rs",
        "pub fn reap(sched: &mut Scheduler, tid: u64) { sched.remove_from_ready_queue(tid); }\npub fn park_then_reap(sched: &mut Scheduler, tid: u64) { sched.block_current(); reap(sched, tid); }",
    );
    assert!(
        validate_block_family_callers_own_no_departure(&one_hop_indirection).is_ok(),
        "documents the gap: a departure moved one call deeper is invisible to the caller rule"
    );
    assert!(
        validate_remove_from_ready_queue_call_sites(&one_hop_indirection).is_err(),
        "the call-site census must still redden on the new, unanchored call site"
    );

    // The fully qualified spelling must not escape the census. It does not
    // carry `=` immediately before the needle, and a mutation reverting
    // `kthread_park` to its inline write is exactly this shape.
    let broken_qualified_publication = with_synthetic_source(
        &sources,
        "kernel/src/task/synthetic_qualified_publication.rs",
        "pub fn park_probe(thread: &mut Thread) { thread.state = crate::task::thread::ThreadState::Blocked; }",
    );
    assert!(validate_blocked_state_publications(&broken_qualified_publication).is_err());
    assert!(validate_blocked_state_publication_family(&broken_qualified_publication).is_err());

    // …and the qualified comparison still must not be read as a publication.
    let qualified_comparison = with_synthetic_source(
        &sources,
        "kernel/src/task/synthetic_qualified_comparison.rs",
        "pub fn is_parked(thread: &Thread) -> bool { thread.state == crate::task::thread::ThreadState::Blocked }",
    );
    assert!(validate_blocked_state_publications(&qualified_comparison).is_ok());

    // A comparison must not be read as a publication, or census A would be
    // unreadable and every re-anchor meaningless.
    let blocked_comparison = with_synthetic_source(
        &sources,
        "kernel/src/task/synthetic_blocked_comparison.rs",
        "pub fn is_parked(thread: &Thread) -> bool { thread.state == ThreadState::Blocked }",
    );
    assert!(validate_blocked_state_publications(&blocked_comparison).is_ok());

    // Laundering the value through a binding evades census A by construction and
    // must be caught by census B.
    let broken_opaque_store = with_synthetic_source(
        &sources,
        "kernel/src/task/synthetic_state_laundering.rs",
        "pub fn launder(thread: &mut Thread, state: ThreadState) { thread.state = state; }",
    );
    assert!(validate_blocked_state_publications(&broken_opaque_store).is_ok());
    assert_eq!(
        validate_opaque_thread_state_stores(&broken_opaque_store).unwrap_err(),
        ["+ kernel/src/task/synthetic_state_laundering.rs :: fn launder  \
         (1 occurrences, expected none)"],
        "the injected store must be the only mismatch"
    );

    // #650 shape 1: a thread *constructed* already blocked is a publication that
    // neither census A nor census B can see — the byte before the path is `:`,
    // and there is no field store. Both controls below are the gap itself, so
    // census C failing is what closes it rather than duplicating cover.
    assert!(validate_thread_state_constructions(&sources).is_ok());
    let blocked_construction = with_synthetic_source(
        &sources,
        "kernel/src/task/synthetic_blocked_construction.rs",
        "pub fn parked() -> Thread { Thread { state: ThreadState::Blocked } }",
    );
    assert!(validate_blocked_state_publications(&blocked_construction).is_ok());
    assert!(validate_opaque_thread_state_stores(&blocked_construction).is_ok());
    assert!(validate_thread_state_constructions(&blocked_construction).is_err());

    // The fully qualified construction must not escape census C either, for the
    // same reason the qualified publication must not escape census A.
    let qualified_construction = with_synthetic_source(
        &sources,
        "kernel/src/task/synthetic_qualified_construction.rs",
        "pub fn parked() -> Thread { Thread { state: crate::task::thread::ThreadState::BlockedOnIO } }",
    );
    assert!(validate_thread_state_constructions(&qualified_construction).is_err());

    // The variant lives in the row tag, so flipping an anchored construction in
    // place — which leaves the row *count* untouched — moves census C too. A
    // census counting only `Blocked` values would be silent here, and a census
    // counting `state:` fields without the tag would be silent here as well.
    let oracle = source(&sources, "kernel/src/task/strand_oracle.rs");
    assert!(oracle.contains("state: ThreadState::Running"));
    let flipped_construction = with_replaced_source(
        &sources,
        "kernel/src/task/strand_oracle.rs",
        oracle.replace("state: ThreadState::Running", "state: ThreadState::Blocked"),
    );
    assert!(validate_thread_state_constructions(&flipped_construction).is_err());

    // …and census C stays readable: a field *declaration* names the type without
    // a variant and is not a construction. Reading it as one would put a row on
    // every struct that has a thread state at all.
    let state_declaration = with_synthetic_source(
        &sources,
        "kernel/src/task/synthetic_state_declaration.rs",
        "pub struct Probe { pub state: ThreadState }",
    );
    assert!(validate_thread_state_constructions(&state_declaration).is_ok());

    // …and the census is scoped to the field named `state`, the same field
    // census B is scoped to. A different field that merely holds a thread state
    // — a remembered prior value, a default — publishes nothing about the
    // thread's own state, and rows on those sites would make census C
    // unreadable. Dropping the field-name guard reddens this.
    let other_state_field = with_synthetic_source(
        &sources,
        "kernel/src/task/synthetic_other_state_field.rs",
        "pub fn probe() -> Probe { Probe { previous_state: ThreadState::Blocked } }",
    );
    assert!(validate_thread_state_constructions(&other_state_field).is_ok());

    // #650 shape 2: an import alias renames the type out of census A's needle
    // and out of census B's exclusion at once. Resolving same-file renamings
    // puts the aliased publication back into census A and the derived family
    // rule; without the resolution both are silent.
    let aliased_publication = with_synthetic_source(
        &sources,
        "kernel/src/task/synthetic_alias_publication.rs",
        "use crate::task::thread::ThreadState as TS;\npub fn park_probe(thread: &mut Thread) { thread.state = TS::Blocked; }",
    );
    assert!(validate_blocked_state_publications(&aliased_publication).is_err());
    assert!(validate_blocked_state_publication_family(&aliased_publication).is_err());
    assert!(validate_opaque_thread_state_stores(&aliased_publication).is_ok());

    // An aliased construction is seen by census C for the same reason.
    let aliased_construction = with_synthetic_source(
        &sources,
        "kernel/src/task/synthetic_alias_construction.rs",
        "use crate::task::thread::ThreadState as TS;\npub fn parked() -> Thread { Thread { state: TS::Blocked } }",
    );
    assert!(validate_thread_state_constructions(&aliased_construction).is_err());

    // …and the renaming itself is censused, which is the part same-file
    // resolution structurally cannot reach: a renaming re-exported under a new
    // name and read from a file carrying no `ThreadState` token at all.
    assert!(validate_thread_state_aliases(&aliased_publication).is_err());
    let unaliased_publication = with_synthetic_source(
        &sources,
        "kernel/src/task/synthetic_unaliased_publication.rs",
        "pub fn park_probe(thread: &mut Thread) { thread.state = ThreadState::Blocked; }",
    );
    assert!(validate_thread_state_aliases(&unaliased_publication).is_ok());

    let broken_group_write = with_synthetic_source(
        &sources,
        "kernel/src/synthetic_group.rs",
        "fn rogue_group(thread: &mut Thread) { thread.thread_group_id = Some(1); }",
    );
    assert!(validate_group_writes(&broken_group_write).is_err());

    let rogue_refusal_consultation = with_synthetic_source(
        &sources,
        "kernel/src/synthetic_init_group_refusal.rs",
        "fn rogue_refusal(manager: &ProcessManager) { let _ = refuses_init_group_clone(manager, 1); }",
    );
    assert!(validate_init_group_refusal_consultations(&rogue_refusal_consultation).is_err());

    let rogue_designated_init_reader = with_synthetic_source(
        &sources,
        "kernel/src/synthetic_designated_init_reader.rs",
        "fn rogue_reader(manager: &ProcessManager) { let _ = manager.designated_init(); }",
    );
    assert!(validate_designated_init_reads(&rogue_designated_init_reader).is_err());

    let clone = source(&sources, "kernel/src/syscall/clone.rs");
    let moved_refusal = clone
        .replacen(
            "let child_pid = manager.allocate_pid();",
            "let child_pid = preallocated_child_pid;",
            1,
        )
        .replacen(
            "if refuses_init_group_clone(manager, parent_tg_id) {",
            "let preallocated_child_pid = manager.allocate_pid();\n    if refuses_init_group_clone(manager, parent_tg_id) {",
            1,
        );
    assert_ne!(moved_refusal, clone, "refusal-ordering mutation anchor");
    assert!(validate_init_group_refusal_ordering(&moved_refusal).is_err());

    let deleted_refusal = clone.replacen(
        "if refuses_init_group_clone(manager, parent_tg_id) {",
        "if false {",
        1,
    );
    assert_ne!(deleted_refusal, clone, "refusal-deletion mutation anchor");
    assert!(validate_init_group_refusal_ordering(&deleted_refusal).is_err());
    let deleted_refusal = with_replaced_source(
        &sources,
        "kernel/src/syscall/clone.rs",
        deleted_refusal,
    );
    assert!(validate_init_group_refusal_consultations(&deleted_refusal).is_err());

    let registry = source(&sources, "kernel/src/test_framework/registry.rs");
    let renamed_refusal_registration = registry.replacen(
        "name: \"init_group_refusal_oracle\"",
        "name: \"init_group_refusal_oracle_renamed\"",
        1,
    );
    assert_ne!(
        renamed_refusal_registration, registry,
        "init-group refusal registration mutation anchor"
    );
    let renamed_refusal_registration = with_replaced_source(
        &sources,
        "kernel/src/test_framework/registry.rs",
        renamed_refusal_registration,
    );
    assert!(validate_init_group_refusal_oracle_pins(&renamed_refusal_registration).is_err());

    let main = source(&sources, "kernel/src/main.rs");
    let missing_x86_refusal_call = main.replacen(
        "teardown::run_x86_init_group_refusal_gate();",
        "/* init-group refusal gate removed */",
        1,
    );
    assert_ne!(
        missing_x86_refusal_call, main,
        "x86 init-group refusal call mutation anchor"
    );
    let missing_x86_refusal_call = with_replaced_source(
        &sources,
        "kernel/src/main.rs",
        missing_x86_refusal_call,
    );
    assert!(validate_init_group_refusal_oracle_pins(&missing_x86_refusal_call).is_err());

    let scripts = p5b_gate_script_sources();
    let strict = source(
        &scripts,
        "docker/qemu/run-aarch64-boot-test-strict.sh",
    );
    let stripped_p5b_pin = strict.replacen(
        "grep -qF -x \"$INIT_GROUP_REFUSAL_ORACLE_LITERAL\"",
        "grep -qF \"[unrelated-marker]\"",
        1,
    );
    assert_ne!(stripped_p5b_pin, strict, "P5b gate-pin mutation anchor");
    let stripped_p5b_pin = with_replaced_source(
        &scripts,
        "docker/qemu/run-aarch64-boot-test-strict.sh",
        stripped_p5b_pin,
    );
    assert!(validate_p5b_gate_script_pins(&stripped_p5b_pin).is_err());

    let service = source(
        &scripts,
        "docker/qemu/run-aarch64-service-sequence-gate.sh",
    );
    let missing_census_bucket = service.replacen(" + count_609", "", 1);
    assert_ne!(
        missing_census_bucket, service,
        "service-sequence census-sum mutation anchor"
    );
    let missing_census_bucket = with_replaced_source(
        &scripts,
        "docker/qemu/run-aarch64-service-sequence-gate.sh",
        missing_census_bucket,
    );
    assert!(validate_p5b_gate_script_pins(&missing_census_bucket).is_err());

    let scheduler = source(&sources, "kernel/src/task/scheduler.rs");
    let broken_scheduler = scheduler.replacen(
        "fn send_resched_ipi(&self) {",
        "fn send_resched_ipi(&self) { crate::trace_count!(EXIT_SGI_SENT);",
        1,
    );
    let broken_sgi =
        with_replaced_source(&sources, "kernel/src/task/scheduler.rs", broken_scheduler);
    assert!(validate_exit_sgi_is_teardown_only(&broken_sgi).is_err());

    let fixture = source(&sources, "kernel/src/memory/frame_allocator_tests.rs");
    let process_memory = source(&sources, "kernel/src/memory/process_memory.rs");

    // R2: the mapper allocator and deleted escape hatches cannot be restored.
    let bypassed_recorder =
        process_memory.replacen("&mut TableRecorder(tables)", "&mut GlobalFrameAllocator", 1);
    let bypassed_recorder = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        bypassed_recorder,
    );
    assert!(validate_process_table_recorder(&bypassed_recorder).is_err());
    for restored_escape in [
        "pub fn mapper(&mut self) {}",
        "pub fn allocate_stack(&mut self) {}",
        "fn deep_copy_pml4_entry() {}",
        "fn deep_copy_l3_entry() {}",
        "fn deep_copy_l2_entry() {}",
    ] {
        let restored = with_replaced_source(
            &sources,
            "kernel/src/memory/process_memory.rs",
            format!("{process_memory}\n{restored_escape}"),
        );
        assert!(validate_process_table_recorder(&restored).is_err());
    }

    // R4: ProcessPageTable's Drop can count but can never return a frame.
    let freeing_drop = process_memory.replacen(
        "impl Drop for ProcessPageTable {\n    fn drop(&mut self) {",
        "impl Drop for ProcessPageTable {\n    fn drop(&mut self) { crate::memory::frame_allocator::deallocate_frame(self.level_4_frame);",
        1,
    );
    let freeing_drop = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        freeing_drop,
    );
    assert!(validate_process_page_table_drop_is_non_freeing(&freeing_drop).is_err());

    // R5: bare, block-wrapped, and qualified raw drops are all rejected.
    for raw_drop in [
        "drop(process.page_table.take());",
        "drop({ process.page_table.take() });",
        "core::mem::drop((process.page_table.take()));",
    ] {
        let process_task = source(&sources, "kernel/src/task/process_task.rs");
        let raw_drop = with_replaced_source(
            &sources,
            "kernel/src/task/process_task.rs",
            format!(
                "{process_task}\nfn synthetic_raw_drop(process: &mut Process) {{ {raw_drop} }}"
            ),
        );
        assert!(validate_process_page_table_dispositions(&raw_drop).is_err());
    }
    let process_task = source(&sources, "kernel/src/task/process_task.rs");
    let wrong_reason = process_task.replacen(
        "page_table.abandon(AbandonReason::NoProofPipeline);",
        "page_table.abandon(AbandonReason::AlreadyTerminated);",
        1,
    );
    assert_ne!(wrong_reason, process_task, "wrong-reason mutation must apply");
    let wrong_reason =
        with_replaced_source(&sources, "kernel/src/task/process_task.rs", wrong_reason);
    assert!(validate_process_page_table_dispositions(&wrong_reason).is_err());
    // The exec-supersede walk is gone: `cleanup_for_exec` is one arch-neutral
    // custody body, and the only frame returns left anywhere in
    // process_memory.rs are the two inside the boot-test custody fixture. These
    // five negatives pin that state through the two named validators that own
    // it, each with a spelling the production source does not use, so the
    // ratchet is proven to recognise spans and resolved calls rather than one
    // literal form.
    const CUSTODY_BODY: &str =
        "        if self.release_mapped_leaves_bounded(budget) != RetireProgress::Complete {\n            return RetireProgress::Budgeted;\n        }\n        self.retire_bounded(pid, budget)";

    // 1. A raw frame return smuggled back into the custody body, block-wrapped.
    let exec_body_frame_return = process_memory.replacen(
        CUSTODY_BODY,
        &format!("{{ deallocate_frame(self.level_4_frame); }}\n{CUSTODY_BODY}"),
        1,
    );
    assert_ne!(
        exec_body_frame_return, process_memory,
        "exec-body frame-return mutation must apply"
    );
    let exec_body_frame_return = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        exec_body_frame_return,
    );
    assert!(validate_frame_return_choke_point(&exec_body_frame_return).is_err());

    // 2. The same free moved to a third function in the same file: the choke
    //    point is file-scoped, so relocating the escape does not launder it.
    let relocated_frame_return = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        format!(
            "{process_memory}\nfn synthetic_exec_release(frame: PhysFrame) {{ deallocate_frame(frame); }}"
        ),
    );
    assert!(validate_frame_return_choke_point(&relocated_frame_return).is_err());

    // 3. The same free spelled as a fully qualified path: the census resolves
    //    call sites, not one import spelling.
    let qualified_frame_return = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        format!(
            "{process_memory}\nfn synthetic_qualified_release(frame: PhysFrame) {{ crate::memory::frame_allocator::deallocate_frame(frame); }}"
        ),
    );
    assert!(validate_frame_return_choke_point(&qualified_frame_return).is_err());

    // 4. A disposition stamp restored inside the custody body, braced so the
    //    spelling differs from the deleted walk's.
    let exec_body_disposition = process_memory.replacen(
        CUSTODY_BODY,
        &format!("self.tables.disposition = {{ Disposition::Retired }};\n{CUSTODY_BODY}"),
        1,
    );
    assert_ne!(
        exec_body_disposition, process_memory,
        "exec-body disposition mutation must apply"
    );
    let exec_body_disposition = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        exec_body_disposition,
    );
    assert!(validate_process_page_table_dispositions(&exec_body_disposition).is_err());

    // 5. The body split back into two architecture-selected copies. The second
    //    copy is itself custody-shaped, so only the single-body clause can fire.
    let split_exec_bodies = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        format!(
            "{process_memory}\nimpl ProcessPageTable {{\n    #[cfg(target_arch = \"x86_64\")]\n    pub(crate) fn cleanup_for_exec(&mut self, pid: u64, budget: &mut u32) -> RetireProgress {{\n{CUSTODY_BODY}\n    }}\n}}"
        ),
    );
    assert!(validate_process_page_table_dispositions(&split_exec_bodies).is_err());
    let abandon_reason_moved_back = process_task
        .replacen(
            "page_table.abandon(AbandonReason::NoProofPipeline);",
            "page_table.abandon({ AbandonReason::NoArchPipeline });",
            1,
        )
        .replacen(
            "let reason = AbandonReason::NoArchPipeline;",
            "let reason = AbandonReason::NoProofPipeline;",
            1,
        );
    let abandon_reason_moved_back = with_replaced_source(
        &sources,
        "kernel/src/task/process_task.rs",
        abandon_reason_moved_back,
    );
    assert!(validate_process_page_table_dispositions(&abandon_reason_moved_back).is_err());

    // R3: a second retirement call, even with a different receiver spelling,
    // is outside the one proof-gated site and must fail exact site membership.
    let extra_retire = with_replaced_source(
        &sources,
        "kernel/src/task/process_task.rs",
        format!(
            "{process_task}\nfn synthetic_retire(page_table: &mut ProcessPageTable, pid: u64, budget: &mut u32) {{ let _ = ProcessPageTable::retire_bounded(page_table, pid, budget); }}"
        ),
    );
    assert!(validate_process_page_table_retire_site(&extra_retire).is_err());
    let extra_reclaim = with_replaced_source(
        &sources,
        "kernel/src/task/process_task.rs",
        format!(
            "{process_task}\nfn synthetic_reclaim(reclaim: &mut PendingProcessReclaim) {{ let _ = PendingProcessReclaim::reclaim_bounded(reclaim); }}"
        ),
    );
    assert!(validate_process_page_table_retire_site(&extra_reclaim).is_err());
    for gate in [
        "proof.blocker().is_none() && peers_clear",
        "!production.cached_root_is_live()",
        "!production.live_row_names_root()",
        "let progress = if clear {",
        "let peers_clear = production.release_root_on_peers();",
    ] {
        let removed_gate = process_task.replacen(gate, "true", 1);
        assert_ne!(removed_gate, process_task, "proof-gate mutation must apply");
        let removed_gate = with_replaced_source(
            &sources,
            "kernel/src/task/process_task.rs",
            removed_gate,
        );
        assert!(validate_process_page_table_retire_site(&removed_gate).is_err());
    }
    let process_manager = source(&sources, "kernel/src/process/manager.rs");
    let cross_file_retire = with_replaced_source(
        &sources,
        "kernel/src/process/manager.rs",
        format!(
            "{process_manager}\nfn synthetic_cross_file_retire(page_table: &mut ProcessPageTable, pid: u64, budget: &mut u32) {{ let _ = page_table.retire_bounded(pid, budget); }}"
        ),
    );
    assert!(validate_process_page_table_retire_site(&cross_file_retire).is_err());

    // Q1/Q2: x86 retirement may drain only in normal context, the IRQ-return
    // hook may only stamp its epoch, and cached root writes remain aarch64-only.
    let x86_context = source(&sources, "kernel/src/interrupts/context_switch.rs");
    let moved_drain = x86_context
        .replacen(
            "crate::task::process_task::reclaim_while_idle(",
            "crate::task::scheduler::idle_spin(",
            1,
        )
        .replacen(
            "    crate::task::scheduler::note_scheduling_epoch(crate::per_cpu::cpu_id());",
            "    crate::task::scheduler::note_scheduling_epoch(crate::per_cpu::cpu_id());\n    process_task::reclaim_deferred_process_resources();",
            1,
        );
    let moved_drain = with_replaced_source(
        &sources,
        "kernel/src/interrupts/context_switch.rs",
        moved_drain,
    );
    assert!(validate_deferred_reclaim_drain_sites(&moved_drain).is_err());

    let second_cached_writer = with_replaced_source(
        &sources,
        "kernel/src/interrupts/context_switch.rs",
        format!(
            "{x86_context}\nfn synthetic_x86_cached_writer(candidate: &mut Thread, new_root: u64) {{ candidate.cached_ttbr0 = new_root; }}"
        ),
    );
    assert!(validate_cached_ttbr0_single_writer(&second_cached_writer).is_err());

    let logged_before_stamp = x86_context.replacen(
        "    crate::task::scheduler::note_scheduling_epoch(crate::per_cpu::cpu_id());",
        "    log::trace!(\"epoch probe\");\n    crate::task::scheduler::note_scheduling_epoch(crate::per_cpu::cpu_id());",
        1,
    );
    let logged_before_stamp = with_replaced_source(
        &sources,
        "kernel/src/interrupts/context_switch.rs",
        logged_before_stamp,
    );
    assert!(validate_x86_epoch_stamp_is_minimal(&logged_before_stamp).is_err());

    let locked_before_stamp = x86_context.replacen(
        "    crate::task::scheduler::note_scheduling_epoch(crate::per_cpu::cpu_id());",
        "    let _unexpected = SCHEDULER.lock();\n    crate::task::scheduler::note_scheduling_epoch(crate::per_cpu::cpu_id());",
        1,
    );
    let locked_before_stamp = with_replaced_source(
        &sources,
        "kernel/src/interrupts/context_switch.rs",
        locked_before_stamp,
    );
    assert!(validate_x86_epoch_stamp_is_minimal(&locked_before_stamp).is_err());

    let statement_before_stamp = x86_context.replacen(
        "    crate::task::scheduler::note_scheduling_epoch(crate::per_cpu::cpu_id());",
        "    core::hint::spin_loop();\n    crate::task::scheduler::note_scheduling_epoch(crate::per_cpu::cpu_id());",
        1,
    );
    let statement_before_stamp = with_replaced_source(
        &sources,
        "kernel/src/interrupts/context_switch.rs",
        statement_before_stamp,
    );
    assert!(validate_x86_epoch_stamp_is_minimal(&statement_before_stamp).is_err());

    let missing_saved_shadow = process_task.replacen(
        "crate::per_cpu::get_saved_process_cr3()",
        "crate::per_cpu::get_next_cr3()",
        1,
    );
    let missing_saved_shadow = with_replaced_source(
        &sources,
        "kernel/src/task/process_task.rs",
        missing_saved_shadow,
    );
    assert!(validate_root_proof_architecture_legs(&missing_saved_shadow).is_err());

    let missing_shadow_clear = process_task.replacen(
        "        clear_shadow_root(page_table.level_4_frame().start_address().as_u64());",
        "        core::hint::spin_loop();",
        1,
    );
    let missing_shadow_clear = with_replaced_source(
        &sources,
        "kernel/src/task/process_task.rs",
        missing_shadow_clear,
    );
    assert!(validate_root_proof_architecture_legs(&missing_shadow_clear).is_err());

    let locked_root_proof = process_task.replacen(
        "        if !snapshot.fence_elapsed(&self.after_epoch)",
        "        let _unexpected = crate::process::manager();\n        if !snapshot.fence_elapsed(&self.after_epoch)",
        1,
    );
    let locked_root_proof = with_replaced_source(
        &sources,
        "kernel/src/task/process_task.rs",
        locked_root_proof,
    );
    assert!(validate_root_proof_architecture_legs(&locked_root_proof).is_err());

    // R6: inventory membership and unconditional declarations are both pinned.
    let provider = source(&sources, "kernel/src/tracing/providers/teardown.rs");
    let missing_pt_reader = provider.replacen("    &PT_ROOT_DROPPED_UNDECIDED,\n", "", 1);
    let missing_pt_reader = with_replaced_source(
        &sources,
        "kernel/src/tracing/providers/teardown.rs",
        missing_pt_reader,
    );
    assert!(validate_process_page_table_counter_inventory(&missing_pt_reader).is_err());
    let conditional_pt_counter = provider.replacen(
        "counter!(PT_TABLE_FRAMES_RECORDED,",
        "#[cfg(target_arch = \"aarch64\")]\ncounter!(PT_TABLE_FRAMES_RECORDED,",
        1,
    );
    let conditional_pt_counter = with_replaced_source(
        &sources,
        "kernel/src/tracing/providers/teardown.rs",
        conditional_pt_counter,
    );
    assert!(validate_process_page_table_counter_inventory(&conditional_pt_counter).is_err());

    // PR-3: inherited root slots must remain fail-closed and classified from
    // allocation-derived ownership rather than population alone.
    let missing_root_refusal = process_memory.replacen(
        "return Err(\"Cannot map into an inherited root page-table slot\");",
        "",
        1,
    );
    let missing_root_refusal = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        missing_root_refusal,
    );
    assert!(validate_root_slot_custody(&missing_root_refusal).is_err());
    let unclassified_root = process_memory.replacen(
        "self.owned_root_slots.contains(slot)",
        "true",
        1,
    );
    let unclassified_root = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        unclassified_root,
    );
    assert!(validate_root_slot_custody(&unclassified_root).is_err());

    // R7: neither explicit disposition path may gain formatting or heap work.
    let logged_abandon = process_memory.replacen(
        "pub(crate) fn abandon(mut self, reason: AbandonReason) {",
        "pub(crate) fn abandon(mut self, reason: AbandonReason) { log::info!(\"abandon\");",
        1,
    );
    let logged_abandon = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        logged_abandon,
    );
    assert!(validate_process_page_table_exit_paths_are_minimal(&logged_abandon).is_err());
    let allocating_drop = process_memory.replacen(
        "impl Drop for ProcessPageTable {\n    fn drop(&mut self) {",
        "impl Drop for ProcessPageTable {\n    fn drop(&mut self) { let _unexpected = Vec::<u8>::new();",
        1,
    );
    let allocating_drop = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        allocating_drop,
    );
    assert!(validate_process_page_table_exit_paths_are_minimal(&allocating_drop).is_err());

    let logged_retire = process_memory.replacen(
        "pub(crate) fn retire_bounded",
        "pub(crate) fn retire_bounded",
        1,
    );
    let logged_retire = logged_retire.replacen(
        "self.tables.disposition = Disposition::Retiring;",
        "log::info!(\"retire\"); self.tables.disposition = Disposition::Retiring;",
        1,
    );
    let logged_retire = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        logged_retire,
    );
    assert!(validate_process_page_table_exit_paths_are_minimal(&logged_retire).is_err());

    // PR-2: virtual-page records precede descriptor publication, decref is
    // fail-closed, and a live leaf can never enter the reuse pool.
    let no_leaf_reserve = process_memory.replacen("self.leaves.try_reserve_page(page_addr)?;", "", 1);
    let no_leaf_reserve = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        no_leaf_reserve,
    );
    assert!(validate_leaf_custody(&no_leaf_reserve).is_err());
    let hollow_leaf_reserve = process_memory.replacen(
        "leaf_slot(&mut self.root)?.child(root)?.child(gig)?.child(span)?;",
        "leaf_slot(&mut self.root)?.child(root)?;",
        1,
    );
    assert_ne!(hollow_leaf_reserve, process_memory, "hollow leaf reserve mutation must apply");
    let hollow_leaf_reserve = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        hollow_leaf_reserve,
    );
    assert!(validate_leaf_custody(&hollow_leaf_reserve).is_err());
    let unmarked_leaf_child = process_memory.replacen("        occupied.set(index);\n", "", 1);
    assert_ne!(unmarked_leaf_child, process_memory, "unmarked leaf child mutation must apply");
    let unmarked_leaf_child = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        unmarked_leaf_child,
    );
    assert!(validate_leaf_custody(&unmarked_leaf_child).is_err());
    let infallible_leaf_slot = process_memory.replacen(
        "Box::<T>::try_new_zeroed().map_err(",
        "Ok::<_, ()>(Box::<T>::new_zeroed()).map_err(",
        1,
    );
    let infallible_leaf_slot = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        infallible_leaf_slot,
    );
    assert!(validate_leaf_custody(&infallible_leaf_slot).is_err());
    let post_publish_record = process_memory.replacen(
        "let mapping = match acquire_leaf_mapping(frame)",
        "let mapping = match classify_after_descriptor(frame)",
        1,
    );
    let post_publish_record = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        post_publish_record,
    );
    assert!(validate_leaf_custody(&post_publish_record).is_err());
    let frame_meta = source(&sources, "kernel/src/memory/frame_meta.rs");
    let fail_open_decref = frame_meta.replacen(
        "if refs == 0 {\n                return Decref::Refused;",
        "if refs == 0 {\n                return Decref::Last;",
        1,
    );
    let fail_open_decref = with_replaced_source(
        &sources,
        "kernel/src/memory/frame_meta.rs",
        fail_open_decref,
    );
    assert!(validate_leaf_custody(&fail_open_decref).is_err());
    let live_leaf_return = frame_meta.replacen(
        "if meta.leaf_refs.load(Ordering::Acquire) != 0 {\n                return Err(ReturnOutcome::RefusedLiveLeaf);",
        "if meta.leaf_refs.load(Ordering::Acquire) != 0 && false {\n                return Err(ReturnOutcome::RefusedLiveLeaf);",
        1,
    );
    let live_leaf_return = with_replaced_source(
        &sources,
        "kernel/src/memory/frame_meta.rs",
        live_leaf_return,
    );
    assert!(validate_leaf_custody(&live_leaf_return).is_err());
    // The re-read after the move: a reference counted in between must hold
    // the frame back.
    let unchecked_reread = frame_meta.replacen(
        "if meta.leaf_refs.load(Ordering::SeqCst) == 0 {\n                return ReturnOutcome::Returned;",
        "if true {\n                return ReturnOutcome::Returned;",
        1,
    );
    let unchecked_reread = with_replaced_source(
        &sources,
        "kernel/src/memory/frame_meta.rs",
        unchecked_reread,
    );
    assert!(validate_leaf_custody(&unchecked_reread).is_err());
    let logged_leaf_release = process_memory.replacen(
        "fn release_leaf_record(record: LeafRecord, frame: PhysFrame) {",
        "fn release_leaf_record(record: LeafRecord, frame: PhysFrame) { log::info!(\"leaf\");",
        1,
    );
    let logged_leaf_release = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        logged_leaf_release,
    );
    assert!(validate_leaf_custody(&logged_leaf_release).is_err());
    let bounded_head = "pub(crate) fn release_mapped_leaves_bounded(&mut self, budget: &mut u32) -> RetireProgress {";
    let logged_bounded_release = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        process_memory.replacen(bounded_head, &format!("{bounded_head} log::info!(\"leaves\");"), 1),
    );
    assert!(validate_leaf_custody(&logged_bounded_release).is_err());
    assert!(validate_process_page_table_exit_paths_are_minimal(&logged_bounded_release).is_err());
    let allocating_bounded_release = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        process_memory.replacen(bounded_head, &format!("{bounded_head} let _unexpected = Vec::<u8>::new();"), 1),
    );
    assert!(validate_leaf_custody(&allocating_bounded_release).is_err());
    assert!(validate_process_page_table_exit_paths_are_minimal(&allocating_bounded_release).is_err());
    let bypassed_bounded_custody = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        process_memory.replacen("Some(record) if shift == 12 => Self::release_leaf_record(", "Some(record) => Self::release_leaf_record(", 1),
    );
    assert!(validate_leaf_custody(&bypassed_bounded_custody).is_err());
    let unrecorded_bounded_free = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        process_memory.replacen(
            "                    _ => {\n                        crate::trace_count!(crate::tracing::providers::teardown::LEAF_CUSTODY_REFUSED);\n                    },",
            "                    _ => { frame_decref(PhysFrame::containing_address(entry.addr())); },",
            1,
        ),
    );
    assert!(validate_leaf_custody(&unrecorded_bounded_free).is_err());
    let restored_fork_incref = with_replaced_source(
        &sources,
        "kernel/src/process/fork.rs",
        format!("{}\nfn synthetic_leaf_bypass(frame: PhysFrame) {{ frame_incref(frame); }}", source(&sources, "kernel/src/process/fork.rs")),
    );
    assert!(validate_leaf_custody(&restored_fork_incref).is_err());
    // File order in manager.rs: the four process builders come first (issue 588's
    // unpublished-construction guard), then the two no-argv exec bodies.
    // The argv paths take custody of a fallibly allocated Box in preparation.
    for n in 4..6 {
        let missing_exec_carrier = replace_nth(
            process_manager,
            "crate::memory::process_memory::UnpublishedPageTable::new(",
            "crate::memory::process_memory::ProcessPageTable::new_unchecked(",
            n,
        );
        let missing_exec_carrier = with_replaced_source(
            &sources,
            "kernel/src/process/manager.rs",
            missing_exec_carrier,
        );
        assert!(validate_leaf_custody(&missing_exec_carrier).is_err());
    }

    for n in 0..2 {
        let missing = replace_nth(process_manager,
            "crate::memory::process_memory::UnpublishedPageTable::from_box(",
            "crate::memory::process_memory::ProcessPageTable::new_unchecked(", n);
        assert!(validate_leaf_custody(&with_replaced_source(
            &sources, "kernel/src/process/manager.rs", missing,
        )).is_err());
    }

    // Restoring the pre-fix early take leaves a live x86 process without an
    // address space when either exec body fails after page-table construction.
    for n in 0..=1 {
        let early_exec_take = replace_nth(
            process_manager,
            "let mut new_page_table = crate::memory::process_memory::UnpublishedPageTable::new(",
            "let _early_take = process.address_space.take();\n        let mut new_page_table = crate::memory::process_memory::UnpublishedPageTable::new(",
            n,
        );
        let early_exec_take =
            with_replaced_source(&sources, "kernel/src/process/manager.rs", early_exec_take);
        assert!(validate_leaf_custody(&early_exec_take).is_err());
    }

    let disabled_x86_release_oracle = process_memory.replacen(
        "[EXEC_FAILED_RELEASE_ORACLE:x86:",
        "[EXEC_FAILED_RELEASE_ORACLE:x86_disabled:",
        1,
    );
    let disabled_x86_release_oracle = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        disabled_x86_release_oracle,
    );
    assert!(validate_leaf_custody(&disabled_x86_release_oracle).is_err());
    assert!(validate_process_page_table_runtime_oracle(&disabled_x86_release_oracle).is_err());

    // The x86 headline return equality and leaf anti-vacuity guard are both
    // load-bearing rather than documentary checks.
    for (needle, replacement) in [
        (
            "!= tables_returned_before + recorded_pre + 1",
            "!= tables_returned_before + recorded_pre + 1 && false",
        ),
        (
            "!= leaf_recorded_before + 1 + clock_leaves {",
            "!= leaf_recorded_before + 1 + clock_leaves && false {",
        ),
    ] {
        let weakened = process_memory.replacen(needle, replacement, 1);
        let weakened =
            with_replaced_source(&sources, "kernel/src/memory/process_memory.rs", weakened);
        assert!(validate_process_page_table_runtime_oracle(&weakened).is_err());
    }

    // O2/G-H: weaken either exact counter assertion and the named validator fails.
    for (needle, replacement) in [
        (
            "after_abandon[3] != start[3] + 1",
            "after_abandon[3] != start[3] + 1 && false",
        ),
        (
            "after_drop[4] != after_abandon[4] + 1",
            "after_drop[4] != after_abandon[4] + 1 && false",
        ),
    ] {
        let weakened = process_memory.replacen(needle, replacement, 1);
        let weakened =
            with_replaced_source(&sources, "kernel/src/memory/process_memory.rs", weakened);
        assert!(validate_process_page_table_runtime_oracle(&weakened).is_err());
    }
    let residual_x86_o3 = process_memory.replacen(
        "after_retire[2] != after_drop[2]",
        "after_retire[2] != after_drop[2] + 1",
        1,
    );
    let residual_x86_o3 = with_replaced_source(
        &sources,
        "kernel/src/memory/process_memory.rs",
        residual_x86_o3,
    );
    assert!(validate_process_page_table_runtime_oracle(&residual_x86_o3).is_err());

    // O1 + leak oracle: removing anti-vacuity mappings or weakening any exact
    // per-PID/baseline equality invalidates the named validator directly.
    let no_sentinels = provider.replacen(
        "map_retire_sentinels(child_page_table.as_mut())",
        "map_retire_sentinels_disabled(child_page_table.as_mut())",
        1,
    );
    let no_sentinels = with_replaced_source(
        &sources,
        "kernel/src/tracing/providers/teardown.rs",
        no_sentinels,
    );
    assert!(validate_pr1c_retirement_oracles(&no_sentinels).is_err());
    for (needle, replacement) in [
        (
            "if !window.kept_nothing()",
            "if !window.kept_nothing() && false",
        ),
        (
            "counts.roots_retired != 1 + pending_old_roots {",
            "counts.roots_retired != 1 + pending_old_roots && false {",
        ),
        (
            "counts.table_frames_recorded != expected_tables + pending_old_tables {",
            "counts.table_frames_recorded != expected_tables + pending_old_tables && false {",
        ),
        (
            "counts.table_frames_returned != counts.table_frames_recorded + counts.roots_retired {",
            "counts.table_frames_returned != counts.table_frames_recorded + counts.roots_retired && false {",
        ),
    ] {
        let weakened = provider.replacen(needle, replacement, 1);
        let weakened = with_replaced_source(
            &sources,
            "kernel/src/tracing/providers/teardown.rs",
            weakened,
        );
        assert!(validate_pr1c_retirement_oracles(&weakened).is_err());
    }
    let unbalanced_x86_marker = provider.replacen(
        "mid_retire={}:kstack_returns={}:balance={}]",
        "mid_retire={}:kstack_returns={}:balance=unchecked]",
        1,
    );
    let unbalanced_x86_marker = with_replaced_source(
        &sources,
        "kernel/src/tracing/providers/teardown.rs",
        unbalanced_x86_marker,
    );
    assert!(validate_pr1c_retirement_oracles(&unbalanced_x86_marker).is_err());
    for (needle, replacement) in [
        (
            "counts.roots_retired != 1 + pending_old_roots {",
            "counts.roots_retired != 1 + pending_old_roots && 1 == 0 {",
        ),
        (
            "counts.table_frames_recorded != expected_tables + pending_old_tables {",
            "counts.table_frames_recorded != expected_tables + pending_old_tables && 1 == 0 {",
        ),
        (
            "counts.table_frames_returned != counts.table_frames_recorded + counts.roots_retired {",
            "counts.table_frames_returned != counts.table_frames_recorded + counts.roots_retired && 1 == 0 {",
        ),
    ] {
        let weakened = provider.replacen(needle, replacement, 1);
        let weakened = with_replaced_source(
            &sources,
            "kernel/src/tracing/providers/teardown.rs",
            weakened,
        );
        assert!(validate_pr1c_retirement_oracles(&weakened).is_err());
    }

    // The frame-metadata probes run in frame_metadata_ratchets_reject_broken_variants.

    // Registration is keyed by the function identity, not display spelling.
    let registry = source(&sources, "kernel/src/test_framework/registry.rs");
    let any_arch = registry.replacen(
        "func: crate::memory::frame_allocator::frame_custody_refusal_gate_test,\n        arch: Arch::Aarch64,",
        "func: crate::memory::frame_allocator::frame_custody_refusal_gate_test,\n        arch: Arch::Any,",
        1,
    );
    let any_arch =
        with_replaced_source(&sources, "kernel/src/test_framework/registry.rs", any_arch);
    assert!(validate_frame_ledger_runtime_oracles(&any_arch).is_err());
    let aliased_registration = format!(
        "use crate::memory::frame_allocator::frame_custody_refusal_gate_test as aliased_frame_custody_gate;\n{registry}\nconst _: Option<fn() -> TestResult> = Some(aliased_frame_custody_gate);"
    );
    let aliased_registration = with_replaced_source(
        &sources,
        "kernel/src/test_framework/registry.rs",
        aliased_registration,
    );
    assert!(validate_frame_ledger_runtime_oracles(&aliased_registration).is_err());
    let duplicate_registration = registry.replacen(
        "    TestDef {\n        name: \"process_manager_init\",",
        "    TestDef { name: \"frame_custody_refusal_gate_x86\", func: crate::memory::frame_allocator::frame_custody_refusal_gate_test, arch: Arch::Any, timeout_ms: 5000, stage: TestStage::EarlyBoot },\n    TestDef {\n        name: \"process_manager_init\",",
        1,
    );
    let duplicate_registration = with_replaced_source(
        &sources,
        "kernel/src/test_framework/registry.rs",
        duplicate_registration,
    );
    assert!(validate_frame_ledger_runtime_oracles(&duplicate_registration).is_err());
    let deleted_healthy_guard = registry.replacen(
        "    TestDef {\n        name: \"frame_custody_healthy_counters\",\n        func: crate::memory::frame_allocator::frame_custody_healthy_counters_test,\n        arch: Arch::Aarch64,\n        timeout_ms: 5000,\n        stage: TestStage::ProcessContext,\n    },\n",
        "",
        1,
    );
    let deleted_healthy_guard = with_replaced_source(
        &sources,
        "kernel/src/test_framework/registry.rs",
        deleted_healthy_guard,
    );
    assert!(validate_frame_ledger_runtime_oracles(&deleted_healthy_guard).is_err());
    let parallel_gate = registry.replacen(
        "stage: TestStage::SerialBoot,",
        "stage: TestStage::EarlyBoot,",
        1,
    );
    let parallel_gate = with_replaced_source(
        &sources,
        "kernel/src/test_framework/registry.rs",
        parallel_gate,
    );
    assert!(validate_frame_ledger_runtime_oracles(&parallel_gate).is_err());
    let executor = source(&sources, "kernel/src/test_framework/executor.rs");
    // Same mutation, re-spelled for the #533 dispatch condition: disarm the
    // join-inline arm and the ratchet must red.
    let nonserial_join = executor.replacen(
        "if target_stage == TestStage::SerialBoot || dispatch_is_serialized() {",
        "if target_stage == TestStage::SerialBoot && false {",
        1,
    );
    let nonserial_join = with_replaced_source(
        &sources,
        "kernel/src/test_framework/executor.rs",
        nonserial_join,
    );
    assert!(validate_frame_ledger_runtime_oracles(&nonserial_join).is_err());
    let nested_false_join = executor.replacen(
        "                if target_stage == TestStage::SerialBoot || dispatch_is_serialized() {\n                    total_failed += join_test_thread(subsystem.id, handle);\n                } else {\n                    handles.push((subsystem.id, handle));\n                }",
        "                if target_stage == TestStage::SerialBoot || dispatch_is_serialized() {\n                    if false {\n                        total_failed += join_test_thread(subsystem.id, handle);\n                    } else {\n                        handles.push((subsystem.id, handle));\n                    }\n                } else {\n                    handles.push((subsystem.id, handle));\n                }",
        1,
    );
    let nested_false_join = with_replaced_source(
        &sources,
        "kernel/src/test_framework/executor.rs",
        nested_false_join,
    );
    assert!(validate_frame_ledger_runtime_oracles(&nested_false_join).is_err());
    let vacuous_timer = registry.replacen("test_timer_ticks()", "TestResult::Pass", 1);
    let vacuous_timer = with_replaced_source(
        &sources,
        "kernel/src/test_framework/registry.rs",
        vacuous_timer,
    );
    assert!(validate_frame_ledger_runtime_oracles(&vacuous_timer).is_err());
    let spin_budget_workqueue = registry.replacen(
        "    work.wait();\n",
        "    for _ in 0..1_000_000 {\n        core::hint::spin_loop();\n    }\n",
        1,
    );
    assert!(validate_workqueue_progress_wait(&spin_budget_workqueue).is_err());
    let unscored_workqueue = registry.replacen(
        "if WORK_RUNS.load(Ordering::SeqCst) != before.wrapping_add(1) {",
        "if WORK_RUNS.load(Ordering::SeqCst) != before.wrapping_add(1) && 1 == 2 {",
        1,
    );
    assert!(validate_workqueue_progress_wait(&unscored_workqueue).is_err());

    let vacuous_frame_tests = with_replaced_source(
        &sources,
        "kernel/src/memory/frame_allocator_tests.rs",
        format!("{fixture}\nfn synthetic_vacuity() {{ if false {{}} }}"),
    );
    assert!(validate_no_vacuous_test_conditions(&vacuous_frame_tests).is_err());
    let vacuous_registry = with_replaced_source(
        &sources,
        "kernel/src/test_framework/registry.rs",
        format!("{registry}\nfn synthetic_vacuity() {{ if true {{}} }}"),
    );
    assert!(validate_no_vacuous_test_conditions(&vacuous_registry).is_err());
    let vacuous_executor = with_replaced_source(
        &sources,
        "kernel/src/test_framework/executor.rs",
        format!("{executor}\nfn synthetic_vacuity() {{ while false {{}} }}"),
    );
    assert!(validate_no_vacuous_test_conditions(&vacuous_executor).is_err());
    let provider = source(&sources, "kernel/src/tracing/providers/teardown.rs");
    let vacuous_provider = with_replaced_source(
        &sources,
        "kernel/src/tracing/providers/teardown.rs",
        format!("{provider}\n#[cfg(any())]\nfn synthetic_vacuity() {{}}"),
    );
    assert!(validate_no_vacuous_test_conditions(&vacuous_provider).is_err());
    let vacuous_and_false = with_replaced_source(
        &sources,
        "kernel/src/memory/frame_allocator_tests.rs",
        format!(
            "{fixture}\nfn synthetic_vacuity_operand() {{ if counters()[0] == 0 && false {{}} }}"
        ),
    );
    assert!(validate_no_vacuous_test_conditions(&vacuous_and_false).is_err());
    let vacuous_false_and = with_replaced_source(
        &sources,
        "kernel/src/test_framework/registry.rs",
        format!(
            "{registry}\nfn synthetic_vacuity_operand() {{ if false && counters_ready() {{}} }}"
        ),
    );
    assert!(validate_no_vacuous_test_conditions(&vacuous_false_and).is_err());

    let harness = repo_text("docker/qemu/run-x86-boot-tests.sh");
    let reverted_custody_pin = harness.replacen(
        "PT_CUSTODY_LITERAL='[PT_CUSTODY_COUNTERS:x86:recorded=14:no_proof=0:no_arch=0:terminated=1:undecided=1:retired=2:returned=14:lost=0:requeued=0]'",
        "PT_CUSTODY_LITERAL='[PT_CUSTODY_COUNTERS:x86:recorded=11:no_proof=0:no_arch=0:terminated=1:undecided=1:retired=1:returned=10:lost=0:requeued=0]'",
        1,
    );
    assert_ne!(
        reverted_custody_pin, harness,
        "custody pin mutation must apply"
    );
    assert!(validate_x86_frame_custody_harness(&reverted_custody_pin).is_err());
    let missing_prod_poll = harness.replacen(
        "            && grep -qF \"$EXEC_FAILED_RELEASE_PROD_LITERAL\" \\\n                \"$OUTPUT_DIR\"/serial_*.txt 2>/dev/null \\\n",
        "",
        1,
    );
    assert_ne!(
        missing_prod_poll, harness,
        "production poll mutation must apply"
    );
    assert!(validate_x86_frame_custody_harness(&missing_prod_poll).is_err());
    let unguarded_census_assignment = harness.replacen(
        "        \"$OUTPUT_DIR\"/serial_*.txt | tail -1) || true\n    test -n \"$PCI_CENSUS_LINE\"",
        "        \"$OUTPUT_DIR\"/serial_*.txt | tail -1)\n    test -n \"$PCI_CENSUS_LINE\"",
        1,
    );
    assert_ne!(
        unguarded_census_assignment, harness,
        "PCI census assignment mutation must apply"
    );
    assert!(validate_x86_frame_custody_harness(&unguarded_census_assignment).is_err());
    assert!(validate_x86_frame_custody_harness(&harness.replace("-eq 1", "-ge 0")).is_err());
    assert!(validate_x86_frame_custody_harness(
        &harness.replace(
            "\n    test \"$passed\" = true\n",
            "\n    test \"$passed\" = true || true\n",
        )
    )
    .is_err());
    assert!(validate_x86_frame_custody_harness(
        &harness.replace("set -euo pipefail", "set -uo pipefail\nset +e")
    )
    .is_err());
    assert!(validate_x86_frame_custody_harness(
        &harness.replace(
            "\n    test \"$passed\" = true\n",
            "\n    exit 0\n    test \"$passed\" = true\n",
        )
    )
    .is_err());
    assert!(validate_x86_frame_custody_harness(
        &harness.replace(
            "recorded=14:no_proof=0:no_arch=0:terminated=1:undecided=1:retired=2:returned=14:lost=0:requeued=0",
            "recorded=3:no_proof=0:no_arch=1:terminated=1:undecided=1",
        )
    )
    .is_err());
    assert!(validate_x86_frame_custody_harness(
        &harness.replace(
            "[PT_RETIRE_COHORT:x86:children=64:retired=65:returned=837:recorded=772:lost=0:no_arch=0:undecided=0:mid_retire=0:kstack_returns=64:balance=0]",
            "[PT_RETIRE_COHORT:x86:.*]",
        )
    )
    .is_err());
    let cohort_count_start = harness
        .find("grep -h -c '\\[TEST:process:x86_retire_cohort:PASS\\]'")
        .expect("x86 cohort count assertion");
    let cohort_equality = harness[cohort_count_start..]
        .find("-eq 1")
        .map(|offset| cohort_count_start + offset)
        .expect("x86 cohort exact count equality");
    let mut weakened_cohort_count = harness.clone();
    weakened_cohort_count.replace_range(cohort_equality..cohort_equality + 5, "-ge 0");
    assert!(validate_x86_frame_custody_harness(&weakened_cohort_count).is_err());

    let missing_counter_reader = provider.replacen("    &FRAME_RETURN_REFUSED_DOUBLE,\n", "", 1);
    assert!(validate_frame_ledger_counter_inventory(&missing_counter_reader).is_err());
    let unproduced_counter = provider.replacen(
        "counter!(\n    FRAME_RETURN_REFUSED_LIVE_LEAF,",
        "counter!(FRAME_RETURN_REFUSED_UNUSED, \"Unproduced frame refusal\");\ncounter!(\n    FRAME_RETURN_REFUSED_LIVE_LEAF,",
        1,
    );
    assert!(validate_frame_ledger_counter_inventory(&unproduced_counter).is_err());
}

/// The ARM64 `timer_delay` re-measurement may only be granted on evidence that
/// the vCPU itself stopped executing. This pins the leniency-granting predicates
/// so a future edit cannot quietly turn the screen into a retry-until-green loop.
fn check_timer_delay_starvation_ratchet(body: &str) -> Result<(), String> {
    let body = body.split_whitespace().collect::<Vec<_>>().join(" ");
    let require = |needle: &str| {
        body.contains(needle)
            .then_some(())
            .ok_or_else(|| format!("missing timer_delay safety anchor: {needle}"))
    };

    // Pin the target and leniency threshold as well as the bound expressions.
    require("const TARGET_MS: u64 = 10;")?;
    require("const MIN_MS: u64 = TARGET_MS / 2;")?;
    require("const MAX_MS: u64 = TARGET_MS * 2;")?;
    require("const CONTAMINATION_STALL_MILLISECONDS: u64 = 1;")?;
    require("TestResult::Fail(\"delay too short on ARM64\")")?;
    require("TestResult::Fail(\"delay too long on ARM64\")")?;
    require("if in_band { return TestResult::Pass;")?;

    // The window uses short IRQ+FIQ-masked slices. Each open window remains
    // open until both premise counters are quiet, subject to a hard cap.
    require("const SLICE_MICROSECONDS: u64 = 100;")?;
    require("const DRAIN_QUIET_MICROSECONDS: u64 = 5;")?;
    require("const DRAIN_CAP_MICROSECONDS: u64 = 1_000;")?;
    require("msr daifset, #3")?;
    require("msr daifclr, #3")?;
    require("if may_open_windows {")?;
    require("timer::elapsed_ticks(now, quiet_start) >= quiet_ticks")?;
    require("timer::elapsed_ticks(now, drain_start) >= cap_ticks")?;
    require("open_window_ticks = open_window_ticks.saturating_add(drain.elapsed_ticks);")?;

    // Counter lookup is per attempt, after preemption is disabled, and an
    // unindexable IRQ or synchronous-exception counter fails closed.
    let preempt = body
        .find("let _preempt_guard = TimerDelayPreemptGuard::enter();")
        .ok_or_else(|| "missing preemption guard".to_owned())?;
    let cpu = body[preempt..]
        .find("Aarch64PerCpu::cpu_id() as usize;")
        .map(|offset| preempt + offset)
        .ok_or_else(|| "CPU id is not sampled after preemption is disabled".to_owned())?;
    if cpu <= preempt {
        return Err("CPU id must be sampled inside the guarded window".to_owned());
    }
    require("let Some(irq) = IRQ_TOTAL.per_cpu.get(cpu) else { return None;")?;
    require("let Some(sync) = SYNC_EXCEPTION_COUNT.get(cpu) else { return None;")?;
    require("_ => false,")?;

    // Only gaps between samples inside the timestamp reads can be credited.
    // The boundary-bracket bookkeeping that caused the review hard-stop must
    // not return under another accidental edit.
    for forbidden in [
        "pre_start_counter",
        "post_end_counter",
        "opening_gap",
        "closing_gap",
    ] {
        if body.contains(forbidden) {
            return Err(format!(
                "timestamp boundary bracket must remain uncredited: {forbidden}"
            ));
        }
    }
    if body
        .matches("host_stall_ticks = host_stall_ticks.saturating_add(slice_stall_ticks);")
        .count()
        != 2
    {
        return Err(
            "host stall credit must come from exactly the completed and final masked slices"
                .to_owned(),
        );
    }
    require("fn sample_counter(samples: &mut u64) -> u64")?;
    require("*samples = samples.saturating_add(1);")?;
    if body.contains("samples = samples.saturating_add(2)")
        || body.contains("samples = samples.saturating_add(3)")
    {
        return Err("sample diagnostics must count each CNTVCT sample at its call site".to_owned());
    }

    // The final partial slice is decided while masked, then pending work is
    // drained before the closing scored timestamp.
    let final_premise = body
        .find("let final_slice_counters = counter_snapshot(cpu);")
        .ok_or_else(|| "missing final masked-slice premise check".to_owned())?;
    let final_drain = body[final_premise..]
        .find("let final_drain = drain_interrupts(")
        .map(|offset| final_premise + offset)
        .ok_or_else(|| "missing final interrupt drain".to_owned())?;
    let closing_timestamp = body[final_drain..]
        .find("let end_ns = timer::nanoseconds_since_base().unwrap_or(0);")
        .map(|offset| final_drain + offset)
        .ok_or_else(|| "final drain must precede the closing timestamp".to_owned())?;
    if !(final_premise < final_drain && final_drain < closing_timestamp) {
        return Err("final premise, drain, and closing timestamp are out of order".to_owned());
    }

    // Only credited stall, large enough to explain the overrun, sends a window
    // back for re-measurement; everything else is a verdict on this attempt.
    require("let host_starved = screened")?;
    require("&& measurement.host_stall_ticks >= contamination_stall_ticks")?;
    require("&& measurement.elapsed_ms.saturating_sub(host_stall_ms) <= MAX_MS;")?;
    require("if !host_starved { return TestResult::Fail(\"delay too long on ARM64\");")?;

    // Re-measurement stays bounded by attempts and by wall clock, and running
    // out of either is a distinct failure rather than a pass.
    require("const MAX_MEASUREMENT_ATTEMPTS: u32 = 4;")?;
    require("const MEASUREMENT_BUDGET_MS: u64 = 400;")?;
    require("TestResult::Fail(\"timer delay never observed an unstarved window on ARM64\")")?;

    Ok(())
}

#[test]
fn timer_delay_retry_is_gated_on_proven_host_starvation() {
    let registry = repo_text("kernel/src/test_framework/registry.rs");
    let body = function_body(&registry, "test_timer_delay");
    check_timer_delay_starvation_ratchet(body).expect("timer_delay starvation safety ratchet");
}

#[test]
fn deliberately_broken_timer_delay_variants_fail_the_ratchet() {
    let registry = repo_text("kernel/src/test_framework/registry.rs");
    let body = function_body(&registry, "test_timer_delay");

    let widened_target = body.replacen(
        "const TARGET_MS: u64 = 10;",
        "const TARGET_MS: u64 = 40;",
        1,
    );
    assert!(check_timer_delay_starvation_ratchet(&widened_target).is_err());

    let skipped_final_drain = body.replacen(
        "let final_drain = drain_interrupts(",
        "let final_drain = skip_interrupt_drain(",
        1,
    );
    assert!(check_timer_delay_starvation_ratchet(&skipped_final_drain).is_err());
}

fn validate_x86_direct_teardown_gates(
    main: &str,
    process_task: &str,
    teardown: &str,
    harness: &str,
) -> Result<(), &'static str> {
    let kernel_main = function_body(main, "kernel_main_on_kernel_stack_checked");
    let retirement_call = kernel_main
        .find("process_task::run_x86_retirement_fence_gate();")
        .ok_or("missing direct x86 retirement-fence call")?;
    let progress_call = kernel_main
        .find("process_task::run_x86_reclaim_progress_gate();")
        .ok_or("missing direct x86 reclaim-progress call")?;
    let cohort_call = kernel_main
        .find("teardown::run_x86_retire_cohort_gate();")
        .ok_or("missing direct x86 cohort call")?;
    let exec_cohort_call = kernel_main
        .find("teardown::run_x86_exec_cohort_gate();")
        .ok_or("missing direct x86 exec cohort call")?;
    let exec_detach_call = kernel_main
        .find("teardown::run_x86_exec_detach_gate();")
        .ok_or("missing direct x86 exec detach call")?;
    let clone_admission_call = kernel_main
        .find("teardown::run_x86_clone_admission_gate();")
        .ok_or("missing direct x86 clone admission call")?;
    if !(retirement_call < progress_call
        && progress_call < cohort_call
        && cohort_call < exec_cohort_call
        && exec_cohort_call < exec_detach_call
        && exec_detach_call < clone_admission_call)
        || !kernel_main.contains("The state-free fence check runs first")
        || !kernel_main.contains("The retire cohort follows")
        || !kernel_main.contains("the exec cohort runs last among page-table cohorts because")
        || !kernel_main.contains("The clone admission gate follows immediately")
    {
        return Err("x86 teardown-gate ordering or rationale changed");
    }

    for (wrapper, body, marker) in [
        (
            "run_x86_retirement_fence_gate",
            "retirement_fence_gate_test",
            "retirement_fence_gate",
        ),
        (
            "run_x86_reclaim_progress_gate",
            "reclaim_progress_gate_test",
            "reclaim_progress_gate",
        ),
    ] {
        let wrapper_body = function_body(process_task, wrapper);
        for suffix in ["START", "PASS", "FAIL"] {
            if !wrapper_body.contains(&format!("[TEST:process:{marker}:{suffix}")) {
                return Err("direct x86 gate wrapper lost a required marker");
            }
        }
        if !wrapper_body.contains("assert!(result.is_pass()")
            || function_body(process_task, body).contains(&format!(
                "[TEST:process:{marker}:PASS]"
            ))
        {
            return Err("direct x86 gate is not fail-loud or has two PASS producers");
        }
        if harness.matches(&format!("TEST:process:{marker}:PASS")).count() != 2 {
            return Err("x86 harness does not poll and count the PASS marker");
        }
        let count_anchor = format!("grep -h -c '\\[TEST:process:{marker}:PASS\\]'");
        let count = harness
            .find(&count_anchor)
            .ok_or("x86 harness lost an exact PASS count")?;
        if !harness[count..].contains("-eq 1") {
            return Err("x86 harness weakened an exactly-once PASS count");
        }
    }

    let cohort_body = function_body(teardown, "fork_exit_defer_reclaim_pairing_test");
    let cohort_wrapper = function_body(teardown, "run_x86_retire_cohort_gate");
    if cohort_body
        .matches("[TEST:process:x86_retire_cohort:PASS]")
        .count()
        != 1
        || cohort_wrapper.contains("[TEST:process:x86_retire_cohort:PASS]")
    {
        return Err("cohort PASS producer is no longer body-only");
    }
    let exec_detach_body = function_body(teardown, "exec_detach_oracle_test");
    let exec_detach_wrapper = function_body(teardown, "run_x86_exec_detach_gate");
    if call_offsets(
        exec_detach_wrapper,
        &code_mask(exec_detach_wrapper),
        "exec_detach_oracle_test",
    )
    .len()
        != 1
        || !exec_detach_wrapper.contains("assert!(result.is_pass()")
        || exec_detach_body
            .matches("[TEST:process:exec_detach_oracle:PASS]")
            .count()
            != 1
        || exec_detach_wrapper.contains("[TEST:process:exec_detach_oracle:PASS]")
    {
        return Err("exec detach PASS producer is no longer body-only");
    }
    let clone_body = function_body(teardown, "clone_admission_oracle_test");
    let clone_wrapper = function_body(teardown, "run_x86_clone_admission_gate");
    if call_offsets(
        clone_wrapper,
        &code_mask(clone_wrapper),
        "clone_admission_oracle_test",
    )
    .len()
        != 1
        || !clone_wrapper.contains("assert!(result.is_pass()")
        || clone_body
            .matches("[TEST:process:clone_admission_oracle:PASS]")
            .count()
            != 1
        || clone_wrapper.contains("[TEST:process:clone_admission_oracle:PASS]")
    {
        return Err("clone admission PASS producer is no longer body-only");
    }
    if harness
        .matches("TEST:process:clone_admission_oracle:PASS")
        .count()
        != 2
    {
        return Err("x86 harness does not poll and count clone admission PASS");
    }
    let clone_count = harness
        .find("grep -h -c '\\[TEST:process:clone_admission_oracle:PASS\\]'")
        .ok_or("x86 harness lost clone admission exact PASS count")?;
    if !harness[clone_count..].contains("-eq 1") {
        return Err("x86 harness weakened clone admission exactly-once PASS count");
    }
    Ok(())
}

#[test]
fn x86_teardown_gates_are_direct_reachable_and_exactly_once() {
    assert_eq!(
        validate_x86_direct_teardown_gates(
            &repo_text("kernel/src/main.rs"),
            &repo_text("kernel/src/task/process_task.rs"),
            &repo_text("kernel/src/tracing/providers/teardown.rs"),
            &repo_text("docker/qemu/run-x86-boot-tests.sh"),
        ),
        Ok(())
    );
}

#[test]
fn x86_naked_entry_continues_into_the_checked_boot_body() {
    let main = repo_text("kernel/src/main.rs");
    let entry = function_body(&main, "kernel_main_on_kernel_stack");
    assert!(entry.contains("\"jmp {continuation}\""));
    assert!(normalized_code(entry)
        .contains("continuation = sym kernel_main_on_kernel_stack_checked,"));
}

#[test]
fn direct_x86_teardown_gate_validator_rejects_ordering_and_duplicate_pass() {
    let main = repo_text("kernel/src/main.rs");
    let process = repo_text("kernel/src/task/process_task.rs");
    let teardown = repo_text("kernel/src/tracing/providers/teardown.rs");
    let harness = repo_text("docker/qemu/run-x86-boot-tests.sh");
    assert_eq!(
        validate_x86_direct_teardown_gates(&main, &process, &teardown, &harness),
        Ok(())
    );

    let reordered = main
        .replacen("process_task::run_x86_retirement_fence_gate();", "SWAP_GATE", 1)
        .replacen(
            "process_task::run_x86_reclaim_progress_gate();",
            "process_task::run_x86_retirement_fence_gate();",
            1,
        )
        .replacen("SWAP_GATE", "process_task::run_x86_reclaim_progress_gate();", 1);
    assert_eq!(
        validate_x86_direct_teardown_gates(&reordered, &process, &teardown, &harness),
        Err("x86 teardown-gate ordering or rationale changed")
    );

    let body = function_body(&process, "retirement_fence_gate_test");
    let duplicate_pass = process.replacen(
        body,
        &format!(
            "{} serial_println!(\"[TEST:process:retirement_fence_gate:PASS]\"); }}",
            body.strip_suffix('}').unwrap(),
        ),
        1,
    );
    assert_eq!(
        validate_x86_direct_teardown_gates(&main, &duplicate_pass, &teardown, &harness),
        Err("direct x86 gate is not fail-loud or has two PASS producers")
    );
}

fn validate_reclaim_progress_topology_arms(process_task: &str) -> Result<(), &'static str> {
    let gate = function_body(process_task, "reclaim_progress_gate_test");
    let gate_mask = code_mask(gate);
    let multi_marker = "if scheduler::MAX_CPUS >= 2";
    let multi_start = code_offsets(gate, &gate_mask, multi_marker)
        .into_iter()
        .next()
        .ok_or("reclaim gate lost its multi-CPU discriminator")?;
    let multi_arm = braced_block(gate, &gate_mask, multi_start)
        .ok_or("reclaim gate multi-CPU arm is not brace balanced")?;
    let one_marker = "else if scheduler::MAX_CPUS == 1";
    let one_start = code_offsets(gate, &gate_mask, one_marker)
        .into_iter()
        .next()
        .ok_or("reclaim gate lost its one-CPU discriminator")?;
    let one_arm = braced_block(gate, &gate_mask, one_start)
        .ok_or("reclaim gate one-CPU arm is not brace balanced")?;
    if one_start <= multi_start + multi_arm.len() || one_arm.contains("target_arch") {
        return Err("reclaim gate topology arms are not selected solely by CPU count");
    }

    let compact = |fragment: &str| normalized_code(fragment).replace(' ', "");
    let multi = compact(multi_arm);
    for required in [
        "letage_advance_cpu=scheduler::MAX_CPUS.saturating_sub(2);",
        "letage_last_cpu=scheduler::MAX_CPUS.saturating_sub(1);",
        "letage_mask=(1<<age_advance_cpu)|(1<<age_last_cpu);",
        "boot_push_parked(age_pid,age_record);",
        "age_63.epochs[age_advance_cpu]=age_63.epochs[age_advance_cpu].wrapping_add(63);",
        "boot_reclaim_locations(age_pid)!=(false,true)",
        "age_64.epochs[age_advance_cpu]=age_64.epochs[age_advance_cpu].wrapping_add(1);",
        "letage_unpark_delta=trace::RECLAIM_UNPARKED_AGE.aggregate().saturating_sub(age_before);",
        "ifage_unpark_delta!=1",
    ] {
        if !multi.contains(required) {
            return Err("reclaim gate multi-CPU age proposition was weakened");
        }
    }

    let one = compact(one_arm);
    for required in [
        "letepoch_cpu=0;",
        "boot_synthetic_park(1<<epoch_cpu,200);",
        "boot_push_parked(epoch_pid,epoch_record);",
        "epoch_advanced.epochs[epoch_cpu]=epoch_advanced.epochs[epoch_cpu].wrapping_add(1);",
        "unpark_sweep_with_snapshot(epoch_advanced,epoch_record.row_epoch_at_park);",
        "letsingle_epoch_delta=trace::RECLAIM_UNPARKED_EPOCH.aggregate().saturating_sub(epoch_before);",
        "ifsingle_epoch_delta!=1",
        "RECLAIM_UNPARKED_AGE.aggregate()!=age_before",
        "boot_reclaim_locations(epoch_pid)!=(true,false)",
    ] {
        if !one.contains(required) {
            return Err("reclaim gate one-CPU epoch proposition was weakened or skipped");
        }
    }
    Ok(())
}

#[test]
fn reclaim_progress_park_unpark_arms_follow_cpu_topology() {
    assert_eq!(
        validate_reclaim_progress_topology_arms(&repo_text(
            "kernel/src/task/process_task.rs"
        )),
        Ok(())
    );
}

#[test]
fn oversized_reclaim_failures_name_every_root_proof_blocker() {
    let process_task = repo_text("kernel/src/task/process_task.rs");
    let gate = function_body(&process_task, "reclaim_progress_gate_test");

    for field in [
        ":root_proof_blocked_epoch_delta={}",
        ":root_proof_blocked_hw_delta={}",
        ":root_proof_blocked_shadow_delta={}",
        ":root_proof_blocked_cached_delta={}",
        ":root_proof_blocked_live_row_delta={}",
        ":oversized_locations={:?}",
    ] {
        assert!(gate.contains(field), "oversized diagnostic lost {field}");
    }
    assert_eq!(gate.matches("fail_oversized_value!(").count(), 14);
    assert_eq!(gate.matches("fail_oversized_debug!(").count(), 2);
    assert!(gate.contains("let first_locations = boot_reclaim_locations(oversized_pid);"));
    assert!(gate.contains("let final_locations = boot_reclaim_locations(oversized_pid);"));
}

#[test]
fn reclaim_progress_topology_validator_rejects_arch_selection_and_a_skipped_counter() {
    let process_task = repo_text("kernel/src/task/process_task.rs");
    let arch_selected = process_task.replacen(
        "if scheduler::MAX_CPUS >= 2",
        "if cfg!(target_arch = \"aarch64\")",
        1,
    );
    assert!(validate_reclaim_progress_topology_arms(&arch_selected).is_err());

    let skipped_counter = process_task.replacen(
        "let single_epoch_delta = trace::RECLAIM_UNPARKED_EPOCH\n            .aggregate()\n            .saturating_sub(epoch_before);",
        "let single_epoch_delta = 1;",
        1,
    );
    assert!(validate_reclaim_progress_topology_arms(&skipped_counter).is_err());
}

fn validate_single_gate_producer_per_arch(main: &str, registry: &str) -> Result<(), ()> {
    let normalized_registry = normalized_code(registry);
    for (function, direct_call) in [
        (
            "fork_exit_defer_reclaim_pairing_test",
            "teardown::run_x86_retire_cohort_gate();",
        ),
        (
            "retirement_fence_gate_test",
            "process_task::run_x86_retirement_fence_gate();",
        ),
        (
            "reclaim_progress_gate_test",
            "process_task::run_x86_reclaim_progress_gate();",
        ),
        (
            "exec_detach_oracle_test",
            "teardown::run_x86_exec_detach_gate();",
        ),
        (
            "clone_admission_oracle_test",
            "teardown::run_x86_clone_admission_gate();",
        ),
    ] {
        let registration = format!(
            "func: crate::{}",
            if matches!(
                function,
                "fork_exit_defer_reclaim_pairing_test"
                    | "exec_detach_oracle_test"
                    | "clone_admission_oracle_test"
            ) {
                format!("tracing::providers::teardown::{function}")
            } else {
                format!("task::process_task::{function}")
            }
        );
        if normalized_registry.matches(&registration).count() != 1 {
            return Err(());
        }
        let offset = normalized_registry.find(&registration).ok_or(())?;
        let entry_start = normalized_registry[..offset]
            .rfind("TestDef {")
            .ok_or(())?;
        let entry_end = normalized_registry[offset..]
            .find("},")
            .map(|end| offset + end)
            .ok_or(())?;
        let entry = &normalized_registry[entry_start..entry_end];
        if !entry.contains("arch: Arch::Aarch64")
            || entry.contains("arch: Arch::Any")
            || entry.contains("arch: Arch::X86_64")
            || !function_body(main, "kernel_main_on_kernel_stack_checked").contains(direct_call)
        {
            return Err(());
        }
    }
    Ok(())
}

#[test]
fn direct_x86_teardown_gates_keep_only_aarch64_registry_producers() {
    assert_eq!(
        validate_single_gate_producer_per_arch(
            &repo_text("kernel/src/main.rs"),
            &repo_text("kernel/src/test_framework/registry.rs"),
        ),
        Ok(())
    );
}

#[test]
fn gate_producer_validator_rejects_arch_any_double_registration() {
    let main = r#"
        fn kernel_main_on_kernel_stack_checked() {
            teardown::run_x86_retire_cohort_gate();
            process_task::run_x86_retirement_fence_gate();
            process_task::run_x86_reclaim_progress_gate();
        }
    "#;
    let registry = r#"
        TestDef { func: crate::tracing::providers::teardown::fork_exit_defer_reclaim_pairing_test, arch: Arch::Aarch64 },
        TestDef { func: crate::task::process_task::retirement_fence_gate_test, arch: Arch::Any },
        TestDef { func: crate::task::process_task::reclaim_progress_gate_test, arch: Arch::Aarch64 },
    "#;
    assert!(validate_single_gate_producer_per_arch(main, registry).is_err());
}

/// Each non-owning reclaim-queue path waits for its queue's lock on both
/// architectures. A holder of either queue masks local interrupts and takes
/// neither PROCESS_MANAGER, a scheduler lock nor the other queue, so a peer's
/// hold is short; a failed try-lock used to abandon the receipt, and its row was
/// settled while its address space leaked (#1693). A receipt is given
/// up only when queue memory cannot be reserved, and only by
/// `push_pending_or_abandon`, which counts it and settles its row; the other
/// paths hand a receipt they cannot queue to it.
fn validate_nonowning_reclaim_queue_acquisitions(process_task: &str) -> Result<(), ()> {
    for (name, locks, refusal, refusals) in [
        (
            "push_pending_or_abandon",
            &["PENDING_PROCESS_RECLAIMS.lock()"][..],
            "if reservation.is_err() { false } else {",
            1,
        ),
        (
            "park_reclaim",
            &["PARKED_PROCESS_RECLAIMS.lock()"][..],
            "if parked.try_reserve(1).is_err() { false } else {",
            1,
        ),
        (
            "unpark_sweep_with_snapshot",
            &["PARKED_PROCESS_RECLAIMS.lock()"][..],
            // Each ended park leaves the parked hold and is queued after it by
            // the publisher, which owns refusal; the sweep has no refusal
            // branch of its own and no staging vector (#3385 review).
            "}); let Some(reclaim) = next else { break; }; push_pending_or_abandon(reclaim, None);",
            0,
        ),
    ] {
        let code = normalized_code(function_body(process_task, name));
        let offsets = locks
            .iter()
            .map(|lock| code.find(lock).ok_or(()))
            .collect::<Result<Vec<_>, _>>()?;
        if code.contains("try_lock")
            || code.contains("target_arch")
            || code.matches(".lock()").count() != locks.len()
            || !offsets.windows(2).all(|pair| pair[0] < pair[1])
            || code.matches("false").count() != refusals
            || !code.contains(refusal)
        {
            return Err(());
        }
        let owner = name == "push_pending_or_abandon";
        if code.contains("abandon_unqueued_reclaim") != owner
            || (!owner && !code.contains("push_pending_or_abandon("))
        {
            return Err(());
        }
    }
    let push = normalized_code(function_body(process_task, "push_pending_or_abandon"));
    let refused = push.find("if !queued {").ok_or(())?;
    let tail = &push[refused..];
    (!push[..refused].contains("abandon_unqueued_reclaim")
        && tail.contains("RECLAIM_ABANDONED_UNQUEUED")
        && tail.contains("abandon_unqueued_reclaim(reclaim);")
        && tail.contains("settle_abandoned_retirement(pid);"))
    .then_some(())
    .ok_or(())
}

#[test]
fn nonowning_reclaim_queue_paths_are_bounded_and_fail_closed() {
    assert_eq!(
        validate_nonowning_reclaim_queue_acquisitions(&process_task_and_reclaim_queue()),
        Ok(())
    );
}

#[test]
fn reclaim_queue_validator_rejects_contention_abandonment() {
    let process_task = process_task_and_reclaim_queue();
    let mutate = |from: &str, to: &str| {
        let mutated = process_task.replacen(from, to, 1);
        assert_ne!(mutated, process_task, "mutation anchor: {from}");
        validate_nonowning_reclaim_queue_acquisitions(&mutated)
    };
    // #1693's producer: the publisher try-locks and gives the receipt up when a
    // peer holds the queue.
    assert!(mutate(
        "let mut pending = PENDING_PROCESS_RECLAIMS.lock();\n        #[cfg(feature = \"boot_tests\")]",
        "let Some(mut pending) = PENDING_PROCESS_RECLAIMS.try_lock() else {\n            return false;\n        };\n        #[cfg(feature = \"boot_tests\")]",
    )
    .is_err());
    // The same try-lock confined to one architecture.
    assert!(mutate(
        "let mut parked = PARKED_PROCESS_RECLAIMS.lock();\n        if parked.try_reserve(1).is_err() {",
        "#[cfg(target_arch = \"aarch64\")]\n        let Some(mut parked) = PARKED_PROCESS_RECLAIMS.try_lock() else {\n            return false;\n        };\n        #[cfg(target_arch = \"x86_64\")]\n        let mut parked = PARKED_PROCESS_RECLAIMS.lock();\n        if parked.try_reserve(1).is_err() {",
    )
    .is_err());
    // A sweep that drops receipts the pending queue cannot take, uncounted and
    // with their rows unsettled.
    assert!(mutate(
        "        push_pending_or_abandon(reclaim, None);\n    }\n}",
        "        abandon_unqueued_reclaim(reclaim);\n    }\n}",
    )
    .is_err());
    // A sweep that takes the pending queue inside its parked hold.
    assert!(mutate(
        "                    record_unpark(reason);\n                    return Some(reclaim);",
        "                    record_unpark(reason);\n                    PENDING_PROCESS_RECLAIMS.lock().push(reclaim);\n                    return None;",
    )
    .is_err());
    // A give-up that is no longer counted.
    assert!(mutate(
        "        crate::trace_count!(crate::tracing::providers::teardown::RECLAIM_ABANDONED_UNQUEUED);\n        abandon_unqueued_reclaim(reclaim);",
        "        abandon_unqueued_reclaim(reclaim);",
    )
    .is_err());
}

fn validate_reclaim_nesting_counter(process_task: &str, provider: &str) -> Result<(), ()> {
    if !provider.contains("counter!(\n    RECLAIM_DRAIN_NESTED_REFUSED,")
        || !provider.contains("&RECLAIM_DRAIN_NESTED_REFUSED,")
    {
        return Err(());
    }
    let body = function_body(process_task, "reclaim_deferred_process_resources");
    let violation = body.find("RECLAIM_CONTEXT_VIOLATIONS").ok_or(())?;
    let compare_exchange = body.find("RECLAIM_DRAIN_ACTIVE").ok_or(())?;
    let nesting = body.find("RECLAIM_DRAIN_NESTED_REFUSED").ok_or(())?;
    if !(violation < compare_exchange && compare_exchange < nesting)
        || body[nesting..].contains("RECLAIM_CONTEXT_VIOLATIONS")
        || !body.contains("the receipt is already queued; the owning drain will take it")
    {
        return Err(());
    }
    Ok(())
}

#[test]
fn benign_reclaim_nesting_has_a_distinct_counter() {
    assert_eq!(
        validate_reclaim_nesting_counter(
            &repo_text("kernel/src/task/reclaim_drain.rs"),
            &repo_text("kernel/src/tracing/providers/teardown.rs"),
        ),
        Ok(())
    );
}

#[test]
fn reclaim_nesting_validator_rejects_context_violation_conflation() {
    let process = r#"
        fn reclaim_deferred_process_resources() {
            trace_count!(RECLAIM_CONTEXT_VIOLATIONS);
            if RECLAIM_DRAIN_ACTIVE.compare_exchange(false, true).is_err() {
                trace_count!(RECLAIM_CONTEXT_VIOLATIONS);
            }
        }
    "#;
    let provider = r#"
        counter!(RECLAIM_DRAIN_NESTED_REFUSED, "nested");
        static COUNTERS: [&Counter; 1] = [&RECLAIM_DRAIN_NESTED_REFUSED,];
    "#;
    assert!(validate_reclaim_nesting_counter(process, provider).is_err());
}

/// #653. The production claim window is entered non-preemptibly and left
/// preemptible, proven by shape rather than by comment.
///
/// The claim is a bare boolean whose only release is the tail of the function
/// that takes it, and a context switch taken from inside the pass does not
/// unwind: the x86 dispatcher restarts `idle_loop` instead of resuming the saved
/// continuation, so the pending release is discarded and reclamation is off for
/// the rest of the boot. Two orderings carry the whole fix, and both are pinned
/// here: the disable must precede the compare-exchange (the gap between a taken
/// claim and a later disable is itself an abandonment window), and each of the
/// two exits from the claimed interval must re-enable.
///
/// The bracket must also be a preemption bracket and not an interrupt bracket —
/// masking here would put page-table retirement, the process-manager lock and
/// row destructors in an IRQ-off window — so the helpers are required to move
/// the per-CPU preempt count on both arches and the claim body is required to
/// contain no interrupt masking of its own.
fn validate_reclaim_preempt_bracket(process_task: &str) -> Result<(), ()> {
    let body = function_body(process_task, "reclaim_deferred_process_resources");
    let mask = code_mask(body);
    let disables = call_offsets(body, &mask, "reclaim_preempt_disable");
    let enables = call_offsets(body, &mask, "reclaim_preempt_enable");
    if disables.len() != 1 || enables.len() != 2 {
        return Err(());
    }
    let claim = body.find("RECLAIM_DRAIN_ACTIVE").ok_or(())?;
    let release = body.rfind("RECLAIM_DRAIN_ACTIVE").ok_or(())?;
    let refused = body.find("RECLAIM_DRAIN_NESTED_REFUSED").ok_or(())?;
    if !(disables[0] < claim && claim < refused && refused < release) {
        return Err(());
    }
    // #655 F3: `disables[0] < claim` only pins the claim ordering above; it does
    // not keep the disable after intervening early returns that must stay enabled.
    let last_early_return = code_offsets(body, &mask, "return;")
        .into_iter()
        .filter(|offset| *offset < claim)
        .max();
    if last_early_return.is_some_and(|early_return| disables[0] <= early_return) {
        return Err(());
    }
    if !(refused < enables[0] && enables[0] < release && release < enables[1]) {
        return Err(());
    }
    if body.contains("arch_without_interrupts") || body.contains("interrupts::disable") {
        return Err(());
    }
    let disable = function_body(process_task, "reclaim_preempt_disable");
    let enable = function_body(process_task, "reclaim_preempt_enable");
    (disable.contains("crate::per_cpu_aarch64::preemption_hold()")
        && disable.contains("crate::per_cpu::preemption_hold()")
        && enable.contains("crate::per_cpu_aarch64::preemption_release()")
        && enable.contains("crate::per_cpu::preemption_release()"))
    .then_some(())
    .ok_or(())
}

#[test]
fn the_production_reclaim_claim_runs_with_preemption_disabled() {
    assert_eq!(
        validate_reclaim_preempt_bracket(&format!(
            "{}\n{}",
            repo_text("kernel/src/task/process_task.rs"),
            repo_text("kernel/src/task/reclaim_drain.rs"),
        )),
        Ok(())
    );
}

/// The shape the validator is written against, so each mutation below removes
/// exactly one thing.
const RECLAIM_BRACKET_FIXTURE: &str = r#"
fn reclaim_preempt_disable() {
    crate::per_cpu_aarch64::preemption_hold();
    crate::per_cpu::preemption_hold();
}
fn reclaim_preempt_enable() {
    crate::per_cpu_aarch64::preemption_release();
    crate::per_cpu::preemption_release();
}
fn reclaim_deferred_process_resources() {
    if reclaim_context_violation() {
        trace_count!(RECLAIM_CONTEXT_VIOLATIONS);
        return;
    }
    if BOOT_RECLAIM_TEST_OWNER.load(Ordering::Acquire) != 0 {
        return;
    }
    reclaim_preempt_disable();
    if RECLAIM_DRAIN_ACTIVE.compare_exchange(false, true).is_err() {
        trace_count!(RECLAIM_DRAIN_NESTED_REFUSED);
        reclaim_preempt_enable();
        return;
    }
    reclaim_deferred_process_resources_for_pass(my_pass, false);
    RECLAIM_DRAIN_ACTIVE.store(false, Ordering::Release);
    reclaim_preempt_enable();
}
"#;

#[test]
fn reclaim_bracket_fixture_is_accepted_so_the_mutations_below_are_meaningful() {
    assert_eq!(validate_reclaim_preempt_bracket(RECLAIM_BRACKET_FIXTURE), Ok(()));
}

#[test]
fn reclaim_bracket_validator_rejects_a_deleted_disable() {
    let mutated = RECLAIM_BRACKET_FIXTURE.replace("    reclaim_preempt_disable();\n", "");
    assert!(validate_reclaim_preempt_bracket(&mutated).is_err());
}

#[test]
fn reclaim_bracket_validator_rejects_a_disable_taken_after_the_claim() {
    let mutated = RECLAIM_BRACKET_FIXTURE
        .replace("    reclaim_preempt_disable();\n", "")
        .replace(
            "    reclaim_deferred_process_resources_for_pass(my_pass, false);\n",
            "    reclaim_preempt_disable();\n    reclaim_deferred_process_resources_for_pass(my_pass, false);\n",
        );
    assert!(validate_reclaim_preempt_bracket(&mutated).is_err());
}

#[test]
fn reclaim_bracket_validator_rejects_a_disable_hoisted_above_the_context_violation_return() {
    let mutated = RECLAIM_BRACKET_FIXTURE
        .replacen("    reclaim_preempt_disable();\n", "", 1)
        .replace(
            "fn reclaim_deferred_process_resources() {\n",
            "fn reclaim_deferred_process_resources() {\n    reclaim_preempt_disable();\n",
        );
    assert!(validate_reclaim_preempt_bracket(&mutated).is_err());
}

#[test]
fn reclaim_bracket_validator_rejects_a_disable_hoisted_above_the_boot_owner_return() {
    let mutated = RECLAIM_BRACKET_FIXTURE
        .replacen("    reclaim_preempt_disable();\n", "", 1)
        .replace(
            "    if BOOT_RECLAIM_TEST_OWNER.load(Ordering::Acquire) != 0 {\n",
            "    reclaim_preempt_disable();\n    if BOOT_RECLAIM_TEST_OWNER.load(Ordering::Acquire) != 0 {\n",
        );
    assert!(validate_reclaim_preempt_bracket(&mutated).is_err());
}

#[test]
fn reclaim_bracket_validator_rejects_a_deleted_refusal_arm_enable() {
    let mutated = RECLAIM_BRACKET_FIXTURE.replace(
        "        trace_count!(RECLAIM_DRAIN_NESTED_REFUSED);\n        reclaim_preempt_enable();\n",
        "        trace_count!(RECLAIM_DRAIN_NESTED_REFUSED);\n",
    );
    assert!(validate_reclaim_preempt_bracket(&mutated).is_err());
}

#[test]
fn reclaim_bracket_validator_rejects_a_deleted_release_enable() {
    let mutated = RECLAIM_BRACKET_FIXTURE.replace(
        "    RECLAIM_DRAIN_ACTIVE.store(false, Ordering::Release);\n    reclaim_preempt_enable();\n",
        "    RECLAIM_DRAIN_ACTIVE.store(false, Ordering::Release);\n",
    );
    assert!(validate_reclaim_preempt_bracket(&mutated).is_err());
}

#[test]
fn reclaim_bracket_validator_rejects_an_interrupt_mask_in_place_of_a_preempt_bracket() {
    let mutated = RECLAIM_BRACKET_FIXTURE
        .replace("crate::per_cpu_aarch64::preemption_hold();", "arch_without_interrupts(|| ());")
        .replace("crate::per_cpu::preemption_hold();", "arch_without_interrupts(|| ());");
    assert!(validate_reclaim_preempt_bracket(&mutated).is_err());
}

fn validate_shadow_root_clear_counter(process_task: &str, provider: &str) -> Result<(), ()> {
    if !provider.contains("counter!(PT_SHADOW_ROOT_CLEARED,")
        || !provider.contains("&PT_SHADOW_ROOT_CLEARED,")
    {
        return Err(());
    }
    let body = function_body(process_task, "clear_shadow_root");
    let clear = body.find("crate::per_cpu::set_saved_process_cr3(0)").ok_or(())?;
    let count = body.find("PT_SHADOW_ROOT_CLEARED").ok_or(())?;
    (clear < count).then_some(()).ok_or(())
}

#[test]
fn shadow_root_clears_are_observable_in_production_counters() {
    assert_eq!(
        validate_shadow_root_clear_counter(
            &repo_text("kernel/src/task/process_task.rs"),
            &repo_text("kernel/src/tracing/providers/teardown.rs"),
        ),
        Ok(())
    );
}

#[test]
fn shadow_root_counter_validator_rejects_an_uncounted_clear() {
    let process = r#"
        fn clear_shadow_root(root: u64) {
            if roots_match(saved(), root) { crate::per_cpu::set_saved_process_cr3(0); }
        }
    "#;
    let provider = r#"
        counter!(PT_SHADOW_ROOT_CLEARED, "cleared");
        static COUNTERS: [&Counter; 1] = [&PT_SHADOW_ROOT_CLEARED,];
    "#;
    assert!(validate_shadow_root_clear_counter(process, provider).is_err());
}

fn validate_x86_leaf_timing_oracle_is_live(
    process_task: &str,
    teardown: &str,
    harness: &str,
) -> Result<(), ()> {
    let defer = function_body(process_task, "defer_process_resources");
    let reclaim = function_body(process_task, "reclaim_bounded");
    let cohort = function_body(teardown, "fork_exit_defer_reclaim_pairing_test");
    if defer.contains("drain_old_page_tables_counted(process)")
        || !defer.contains("core::mem::take(&mut process.pending_old_page_tables)")
        || !reclaim.contains("drain_old_page_tables_counted(")
        || !cohort.contains("if iteration == 0")
        || !cohort.contains("pending_old_page_tables.push(")
        || !cohort.contains("ProcessPageTable::new()")
        || !cohort.contains("TEARDOWN_MASKED_FRAMES_WALKED")
        || !cohort.contains("!= 0")
        || !harness.contains(
            "PT_COHORT_LITERAL='[PT_RETIRE_COHORT:x86:children=64:retired=65:returned=837:recorded=772:lost=0:no_arch=0:undecided=0:mid_retire=0:kstack_returns=64:balance=0]'",
        )
    {
        return Err(());
    }
    Ok(())
}

#[test]
fn x86_leaf_timing_oracle_has_an_exec_root_producer_in_its_window() {
    assert_eq!(
        validate_x86_leaf_timing_oracle_is_live(
            &repo_text("kernel/src/task/process_task.rs"),
            &repo_text("kernel/src/tracing/providers/teardown.rs"),
            &repo_text("docker/qemu/run-x86-boot-tests.sh"),
        ),
        Ok(())
    );
}

#[test]
fn leaf_timing_oracle_validator_rejects_an_empty_old_root_fixture() {
    let process = r#"
        fn defer_process_resources(process: &mut Process) {
            let old_page_tables = core::mem::take(&mut process.pending_old_page_tables);
        }
        fn reclaim_bounded() { drain_old_page_tables_counted(); }
    "#;
    let teardown = r#"
        fn fork_exit_defer_reclaim_pairing_test() {
            if iteration == 0 { let old = ProcessPageTable::new(); }
            if TEARDOWN_MASKED_FRAMES_WALKED.aggregate() != 0 { fail(); }
        }
    "#;
    let harness = "PT_COHORT_LITERAL='[PT_RETIRE_COHORT:x86:children=64:retired=65:returned=837:recorded=772:lost=0:no_arch=0:undecided=0:mid_retire=0:kstack_returns=64:balance=0]'";
    assert!(validate_x86_leaf_timing_oracle_is_live(process, teardown, harness).is_err());
}

/// A census emitter's emissions: one `serial_println!` or `diag_println!` (ruling F26; the
/// diagnostic macro keeps the line on serial and off the screen consoles).
fn emissions(body: &str) -> usize {
    body.matches("serial_println!").count() + body.matches("diag_println!").count()
}

fn validate_production_root_custody_summary(
    provider: &str,
    procfs_trace: &str,
    x86_main: &str,
    arm_main: &str,
) -> Result<(), ()> {
    let marker = "pub fn emit_root_custody_summary";
    let declaration = provider.find(marker).ok_or(())?;
    let prefix_start = provider[..declaration]
        .rfind('}')
        .map(|offset| offset + 1)
        .unwrap_or(0);
    if provider[prefix_start..declaration].contains("boot_tests") {
        return Err(());
    }
    let body = function_body(provider, "emit_root_custody_summary");
    for required in [
        "PT_ROOT_ABANDONED_NO_PROOF",
        "PT_ROOT_ABANDONED_NO_ARCH",
        "PT_ROOT_ABANDONED_TERMINATED",
        "PT_ROOT_DROPPED_UNDECIDED",
        "PT_ROOT_DROPPED_MID_RETIRE",
        "PT_ROOTS_RETIRED",
        "[PT_ROOT_CUSTODY:",
    ] {
        if !body.contains(required) {
            return Err(());
        }
    }
    if emissions(&body) != 1
        || !function_body(procfs_trace, "generate_counters")
            .contains("emit_root_custody_summary();")
        || !function_body(x86_main, "kernel_main_on_kernel_stack_checked")
            .contains("emit_root_custody_summary();")
        || !function_body(arm_main, "kernel_main").contains("emit_root_custody_summary();")
    {
        return Err(());
    }
    Ok(())
}

#[test]
fn production_boot_and_heartbeat_emit_root_custody_summary() {
    assert_eq!(
        validate_production_root_custody_summary(
            &repo_text("kernel/src/tracing/providers/teardown.rs"),
            &repo_text("kernel/src/fs/procfs/trace.rs"),
            &repo_text("kernel/src/main.rs"),
            &repo_text("kernel/src/main_aarch64.rs"),
        ),
        Ok(())
    );
}

#[test]
fn root_custody_summary_validator_rejects_a_boot_tests_only_emitter() {
    let provider = r#"
        #[cfg(feature = "boot_tests")]
        pub fn emit_root_custody_summary() {
            serial_println!("[PT_ROOT_CUSTODY:{}:{}:{}:{}:{}:{}]",
                PT_ROOT_ABANDONED_NO_PROOF, PT_ROOT_ABANDONED_NO_ARCH,
                PT_ROOT_ABANDONED_TERMINATED, PT_ROOT_DROPPED_UNDECIDED,
                PT_ROOT_DROPPED_MID_RETIRE, PT_ROOTS_RETIRED);
        }
    "#;
    let caller = "fn generate_counters() { emit_root_custody_summary(); }";
    let main = "fn kernel_main_on_kernel_stack_checked() { emit_root_custody_summary(); }";
    assert!(validate_production_root_custody_summary(provider, caller, main, main).is_err());
}

fn validate_qemu_accelerator_and_cpu_knobs(source: &str) -> Result<(), &'static str> {
    let main = function_body(source, "main");
    for required in [
        "env::var(\"BREENIX_QEMU_ACCEL\")",
        "Ok(\"tcg\") => \"tcg\"",
        "Ok(\"kvm\") => \"kvm\"",
        "Ok(\"hvf\") => \"hvf\"",
        "Ok(\"whpx\") => \"whpx\"",
        "_ => \"tcg\"",
        "format!(\"{},accel={}\", profile.machine(), qemu_accel)",
        "machine.as_str()",
    ] {
        if !main.contains(required) {
            return Err("qemu accelerator knob lost its allowlist or TCG fallback");
        }
    }
    for required in [
        "env::var(\"BREENIX_QEMU_CPU\")",
        "Ok(\"qemu64\") => \"qemu64\"",
        "Ok(\"host\") => \"host\"",
        "Ok(\"max\") => \"max\"",
        "_ => \"qemu64\"",
        "\"-cpu\"",
        "qemu_cpu",
    ] {
        if !main.contains(required) {
            return Err("qemu CPU knob lost its allowlist or qemu64 fallback");
        }
    }
    for variable in ["BREENIX_QEMU_ACCEL", "BREENIX_QEMU_CPU"] {
        if main.contains(&format!("env::var(\"{variable}\").unwrap_or")) {
            return Err("qemu knob accepts an unvalidated environment value");
        }
    }
    Ok(())
}

#[test]
fn qemu_accelerator_is_opt_in_allowlisted_and_defaults_to_tcg() {
    let source = repo_text("src/bin/qemu-uefi.rs");
    assert_eq!(validate_qemu_accelerator_and_cpu_knobs(&source), Ok(()));
}

#[test]
fn qemu_accelerator_validator_rejects_unvalidated_environment_input() {
    let unvalidated_accelerator = r#"
        fn main() {
            let qemu_accel = env::var("BREENIX_QEMU_ACCEL")
                .unwrap_or_else(|_| "tcg".to_string());
            let qemu_cpu = match env::var("BREENIX_QEMU_CPU").as_deref() {
                Ok("qemu64") => "qemu64",
                Ok("host") => "host",
                Ok("max") => "max",
                _ => "qemu64",
            };
            let machine = format!("pc,accel={}", qemu_accel);
            qemu.args(["-machine", machine.as_str(), "-cpu", qemu_cpu]);
        }
    "#;
    let unvalidated_cpu = r#"
        fn main() {
            let qemu_accel = match env::var("BREENIX_QEMU_ACCEL").as_deref() {
                Ok("tcg") => "tcg",
                Ok("kvm") => "kvm",
                Ok("hvf") => "hvf",
                Ok("whpx") => "whpx",
                _ => "tcg",
            };
            let qemu_cpu = env::var("BREENIX_QEMU_CPU")
                .unwrap_or_else(|_| "qemu64".to_string());
            let machine = format!("pc,accel={}", qemu_accel);
            qemu.args(["-machine", machine.as_str(), "-cpu", qemu_cpu.as_str()]);
        }
    "#;
    assert!(validate_qemu_accelerator_and_cpu_knobs(unvalidated_accelerator).is_err());
    assert!(validate_qemu_accelerator_and_cpu_knobs(unvalidated_cpu).is_err());
}

fn validate_rust_fork_library_override(build_script: &str, xtask: &str) -> Result<(), ()> {
    const ENV: &str = "BREENIX_RUST_FORK_LIBRARY";
    let shell_assignment = format!(
        r#"RUST_FORK_LIBRARY="${{{ENV}:-$PROJECT_ROOT/rust-fork/library}}""#
    );
    let rust_env_lookup = "std::env::var_os(RUST_FORK_LIBRARY_ENV)";
    if !build_script.contains(ENV)
        || !build_script.contains(&shell_assignment)
        || !build_script.contains("__CARGO_TESTS_ONLY_SRC_ROOT=\"$RUST_FORK_LIBRARY\"")
        || !build_script.contains("\"$RUST_FORK_TOOL\" verify")
        || !xtask.contains(&format!("const RUST_FORK_LIBRARY_ENV: &str = \"{ENV}\";"))
        || !xtask.contains(&rust_env_lookup)
        || !xtask.contains(".map(PathBuf::from)")
        || !xtask.contains(".join(\"rust-fork/library\")")
        || !xtask.contains(".env(RUST_FORK_LIBRARY_ENV, &rust_fork_library)")
        || !xtask.contains("Forked Rust library not found at {}. Set {}")
        || !xtask.contains("RUST_FORK_LIBRARY_ENV")
    {
        return Err(());
    }
    Ok(())
}

#[test]
fn rust_fork_library_paths_are_overrideable_in_both_builders() {
    assert_eq!(
        validate_rust_fork_library_override(
            &repo_text("userspace/programs/build.sh"),
            &repo_text("xtask/src/main.rs"),
        ),
        Ok(())
    );
}

#[test]
fn rust_fork_library_override_validator_rejects_hardcoded_paths() {
    let hardcoded_build_script = r#"
        RUST_FORK_LIBRARY="$PROJECT_ROOT/rust-fork/library"
        __CARGO_TESTS_ONLY_SRC_ROOT="$RUST_FORK_LIBRARY"
        echo "forked Rust library not found at $RUST_FORK_LIBRARY"
    "#;
    let hardcoded_xtask = r#"
        const RUST_FORK_LIBRARY_ENV: &str = "BREENIX_RUST_FORK_LIBRARY";
        let rust_fork_library = std::env::current_dir()
            .unwrap_or_default()
            .join("rust-fork/library");
        .env("__CARGO_TESTS_ONLY_SRC_ROOT", &rust_fork_library)
        bail!("Forked Rust library not found at {}. Set {}", path, RUST_FORK_LIBRARY_ENV);
    "#;
    assert!(validate_rust_fork_library_override(hardcoded_build_script, hardcoded_xtask).is_err());
}

fn validate_box_leak_censuses(sources: &[(String, String)]) -> Result<(), String> {
    let owned_value_leaks = census(sources, |source, mask| {
        code_offsets(source, mask, "Box::leak(Box::new(")
    });
    validate_census(&owned_value_leaks, &[])
        .map_err(|diff| format!("Box::leak(Box::new( census changed\n{}", diff.join("\n")))?;

    let all_box_leaks = census(sources, |source, mask| {
        code_offsets(source, mask, "Box::leak(")
    });
    if all_box_leaks.is_empty() {
        return Err("Box::leak companion census became vacuous".to_owned());
    }
    validate_census(&all_box_leaks, BOX_LEAK_CALLS)
        .map_err(|diff| format!("Box::leak companion census changed\n{}", diff.join("\n")))
}

fn validate_kernel_stack_ownership_gate_launch(main: &str, registry: &str) -> Result<(), String> {
    const X86_CALL: &str = "teardown::run_x86_kernel_stack_ownership_gate();";
    let main_mask = code_mask(main);
    if code_offsets(main, &main_mask, X86_CALL).len() != 1 {
        return Err("x86 kernel-stack ownership gate launch is not unique".to_owned());
    }
    let kernel_main = function_body(main, "kernel_main_on_kernel_stack_checked");
    if code_offsets(kernel_main, &code_mask(kernel_main), X86_CALL).len() != 1 {
        return Err("x86 kernel-stack ownership gate left kernel_main_on_kernel_stack_checked".to_owned());
    }

    let registry_mask = code_mask(registry);
    let registrations = identifier_offsets(
        registry,
        &registry_mask,
        "kernel_stack_ownership_oracle_test",
    );
    if registrations.len() != 1
        || registry
            .matches("name: \"kernel_stack_ownership_oracle\"")
            .count()
            != 1
    {
        return Err("aarch64 kernel-stack ownership registration is not unique".to_owned());
    }
    let entry = enclosing_test_def(registry, &registry_mask, registrations[0])
        .ok_or_else(|| "kernel-stack ownership function is not inside a TestDef".to_owned())?;
    if entry
        .matches("name: \"kernel_stack_ownership_oracle\"")
        .count()
        != 1
        || entry
            .matches(
                "func: crate::tracing::providers::teardown::kernel_stack_ownership_oracle_test",
            )
            .count()
            != 1
        || !entry.contains("arch: Arch::Aarch64")
        || entry.contains("arch: Arch::Any")
        || entry.contains("arch: Arch::X86_64")
    {
        return Err(
            "kernel-stack ownership TestDef changed name, target, or architecture".to_owned(),
        );
    }
    Ok(())
}

fn code_offset_once(source: &str, needle: &str) -> Result<usize, String> {
    let offsets = code_offsets(source, &code_mask(source), needle);
    if offsets.len() != 1 {
        return Err(format!(
            "expected exactly one `{needle}`, found {}",
            offsets.len()
        ));
    }
    Ok(offsets[0])
}

/// `KernelStack::drop` refuses a stack a CPU may still be on before anything
/// of it is given back: one counted, fail-closed live-slot refusal, then
/// `return_slot`. That classifies the slot for the cohort before the stack is
/// unmapped, and counts the return after (E1-10: one allocator for both
/// architectures). The frames go back only through the stack window, after
/// the flush that covers them, not straight to the frame allocator.
fn check_kernel_stack_drop_release_order(kernel_stack: &str) -> Result<(), String> {
    let drop_body = function_body(kernel_stack, "drop");
    let drop_mask = code_mask(drop_body);
    let live_checks = code_offsets(drop_body, &drop_mask, "if is_kernel_stack_slot_live(");
    if live_checks.len() != 1 {
        return Err(format!(
            "KernelStack::drop must have one runtime live-slot refusal, found {}",
            live_checks.len()
        ));
    }
    let release = code_offset_once(drop_body, "self.return_slot()")?;
    let other_releases = ["free_stack_slot(", ".release(", "kstack_core::release("]
        .iter()
        .any(|needle| !code_offsets(drop_body, &drop_mask, needle).is_empty());
    if live_checks[0] > release || other_releases {
        return Err("KernelStack::drop releases a slot before refusing a live owner".to_owned());
    }
    let refusal = braced_block(drop_body, &drop_mask, live_checks[0])
        .ok_or_else(|| "KernelStack::drop live-slot refusal is not braced".to_owned())?;
    if !refusal.contains("KSTACK_DROP_REFUSED_LIVE.fetch_add(") || !refusal.contains("return;") {
        return Err("KernelStack::drop live-slot check is not a fail-closed refusal".to_owned());
    }
    let return_slot = function_body(kernel_stack, "return_slot");
    let classify = code_offset_once(return_slot, "cohort_note_return(")?;
    let unmap = code_offset_once(return_slot, "free_stack_slot(self.allocation)")?;
    let counted = code_offset_once(return_slot, "KSTACK_SLOTS_FREED.fetch_add(")?;
    if !(classify < unmap && unmap < counted) {
        return Err("return_slot unmaps a stack before classifying it, or counts it first".to_owned());
    }
    let free = function_body(kernel_stack, "free_stack_slot");
    let free_mask = code_mask(free);
    if code_offsets(free, &free_mask, ".release(allocation)").len() != 1
        || !code_offsets(free, &free_mask, "deallocate_frame(").is_empty()
    {
        return Err("free_stack_slot returns frames without the stack window's flush".to_owned());
    }
    Ok(())
}

/// x86 `release_batch` frees each stack through its own drop, so the drop's
/// live refusal applies to each, and the stack window's pending list makes
/// one flush cover the batch before any frame or VA goes back (#1712, E1-10).
fn check_kernel_stack_batch_release_order(kernel_stack: &str) -> Result<(), String> {
    let body = function_body(kernel_stack, "release_batch");
    let mask = code_mask(body);
    code_offset_once(body, "drop(stack)")?;
    for bypass in ["free_stack_slot(", "return_slot(", "deallocate_frame(", "ManuallyDrop", "forget("] {
        if !code_offsets(body, &mask, bypass).is_empty() {
            return Err(format!("release_batch frees a stack around its drop: `{bypass}`"));
        }
    }
    Ok(())
}

fn check_kernel_stack_map_refusal_order(kernel_page_table: &str) -> Result<(), String> {
    let map_body = function_body(kernel_page_table, "map_kernel_page");
    let map_mask = code_mask(map_body);
    let refusals = code_offsets(
        map_body,
        &map_mask,
        "if crate::memory::kernel_stack::is_kernel_stack_va(",
    );
    if refusals.len() != 1 {
        return Err(format!(
            "map_kernel_page must have one kernel-stack PTE refusal, found {}",
            refusals.len()
        ));
    }
    let refusal = braced_block(map_body, &map_mask, refusals[0])
        .ok_or_else(|| "map_kernel_page refusal is not braced".to_owned())?;
    if !refusal.contains("PageTableFlags::PRESENT")
        || !refusal.contains("note_kernel_stack_pte_overwrite_refused()")
        || !refusal.contains("return Err(")
    {
        return Err("map_kernel_page present-PTE check is not a counted refusal".to_owned());
    }
    let set_frame = code_offset_once(
        map_body,
        "pt[pt_index].set_frame(page_frame, flags)",
    )?;
    if refusals[0] >= set_frame {
        return Err(
            "map_kernel_page installs a kernel-stack PTE before refusing overwrite".to_owned(),
        );
    }
    Ok(())
}

fn check_kernel_stack_allocator_live_guards(kernel_stack: &str) -> Result<(), String> {
    let functions = module_function_bodies(kernel_stack);
    let guarded_allocators: Vec<_> = functions
        .get("allocate_kernel_stack")
        .into_iter()
        .flatten()
        .filter(|body| body.contains("KSTACK_LIVE_SLOT_CHECKS.fetch_add("))
        .copied()
        .collect();
    // E1-10: one allocator serves both architectures.
    if guarded_allocators.len() != 1 {
        return Err(format!(
            "expected one guarded kernel-stack allocator, found {}",
            guarded_allocators.len()
        ));
    }
    for body in guarded_allocators {
        let mask = code_mask(body);
        let runtime_checks = code_offsets(body, &mask, "if is_kernel_stack_slot_live(");
        if runtime_checks.len() != 1 {
            return Err("kernel-stack allocator live-slot guard is not one runtime if".to_owned());
        }
        let refusal = braced_block(body, &mask, runtime_checks[0])
            .ok_or_else(|| "kernel-stack allocator live-slot guard is not braced".to_owned())?;
        if !refusal.contains("KSTACK_LIVE_SLOT_REFUSALS.fetch_add(")
            || !refusal.contains("return Err(")
        {
            return Err(
                "kernel-stack allocator live-slot guard does not count and return Err".to_owned(),
            );
        }
        for debug_assertion in code_offsets(body, &mask, "debug_assert!") {
            let Some(open) = next_code(body, &mask, debug_assertion + "debug_assert!".len()) else {
                return Err("kernel-stack allocator has a malformed debug_assert!".to_owned());
            };
            let Some(close) = matching_paren(body, &mask, open) else {
                return Err("kernel-stack allocator has an unterminated debug_assert!".to_owned());
            };
            if !code_offsets(
                &body[open + 1..close],
                &code_mask(&body[open + 1..close]),
                "is_kernel_stack_slot_live",
            )
            .is_empty()
            {
                return Err("kernel-stack live-slot guard regressed to debug_assert!".to_owned());
            }
        }
    }
    Ok(())
}

/// The reclaimed `Box<Thread>` values must be freed with the scheduler lock
/// RELEASED, and with interrupts masked ONLY on aarch64.
///
/// Freeing one runs `KernelStack::drop`. On aarch64 that reaches
/// `free_kernel_stack`, which takes `ARM64_STACK_BITMAP`; doing that with
/// interrupts ENABLED is link 1 of the #609 chain — see
/// `planning/teardown-unification/609-RCA-RETRACTION-2026-08-21.md` §2.3,
/// which names this exact drop as the way a holder of that lock became
/// preemptible. Masking the free closes that link, and #632 having made the
/// bitmap lock an `IrqSafeMutex` is what bounds the masked wait.
///
/// On x86_64 there is no such race, and the same drop instead walks
/// `KERNEL_STACK_SIZE / 4096` pages taking the kernel page-table lock and the
/// frame-allocator lock per page. Masking THAT would put an unbounded page-table
/// teardown in a no-interrupt window on a path reachable from
/// `interrupts/context_switch.rs`. So the release is arch-scoped, and this pins
/// both halves: neither may drift to the other's shape.
///
/// It must equally not run under the scheduler lock, so the harvest's guard
/// scope has to end before the release call.
///
/// This check previously required the drop to sit AFTER `without_interrupts`
/// returned on every arch. That pinned the pre-#609 shape.
fn check_reclaimed_threads_release_is_arch_scoped(scheduler: &str) -> Result<(), String> {
    let functions = module_function_bodies(scheduler);
    let wrappers: Vec<_> = functions
        .get("reclaim_terminated_threads")
        .into_iter()
        .flatten()
        .filter(|body| body.contains("without_interrupts("))
        .copied()
        .collect();
    if wrappers.len() != 1 {
        return Err(format!(
            "expected one free reclaim_terminated_threads wrapper, found {}",
            wrappers.len()
        ));
    }
    let body = wrappers[0];
    let mask = code_mask(body);
    let binding = code_offset_once(body, "let reclaimed_threads =")?;
    let without = code_offset_once(body, "without_interrupts(")?;
    let release = code_offset_once(body, "release_reclaimed_threads(reclaimed_threads)")?;
    let open = next_code(body, &mask, without + "without_interrupts".len())
        .ok_or_else(|| "without_interrupts call has no argument list".to_owned())?;
    let close = matching_paren(body, &mask, open)
        .ok_or_else(|| "without_interrupts call has no closing parenthesis".to_owned())?;
    if !(binding < without && close < release) {
        return Err(
            "reclaimed Box<Thread> values are not harvested under the mask and released after it"
                .to_owned(),
        );
    }
    if !code_offsets(body, &mask, "drop(reclaimed_threads)").is_empty() {
        return Err(
            "reclaim_terminated_threads must delegate the free to release_reclaimed_threads"
                .to_owned(),
        );
    }

    // The two arch arms, classified by the cfg attribute that immediately
    // precedes each definition rather than by their order in the file.
    let scheduler_mask = code_mask(scheduler);
    let definitions = code_offsets(scheduler, &scheduler_mask, "fn release_reclaimed_threads(");
    if definitions.len() != 2 {
        return Err(format!(
            "expected exactly two release_reclaimed_threads definitions, found {}",
            definitions.len()
        ));
    }
    let mut masked_arm = None;
    let mut unmasked_arm = None;
    for definition in definitions {
        let preamble = &scheduler[..definition];
        let is_aarch64 = preamble.rfind("#[cfg(target_arch = \"aarch64\")]");
        let is_other = preamble.rfind("#[cfg(not(target_arch = \"aarch64\"))]");
        let arm = braced_block(scheduler, &scheduler_mask, definition)
            .ok_or_else(|| "release_reclaimed_threads has no body".to_owned())?;
        match (is_aarch64, is_other) {
            (Some(aarch64_at), Some(other_at)) if aarch64_at > other_at => {
                masked_arm = Some(arm)
            }
            (Some(_), None) => masked_arm = Some(arm),
            (Some(_), Some(_)) | (None, Some(_)) => unmasked_arm = Some(arm),
            (None, None) => {
                return Err("release_reclaimed_threads definition carries no arch cfg".to_owned())
            }
        }
    }
    let masked_arm = masked_arm
        .ok_or_else(|| "no #[cfg(target_arch = \"aarch64\")] release_reclaimed_threads".to_owned())?;
    let unmasked_arm = unmasked_arm.ok_or_else(|| {
        "no #[cfg(not(target_arch = \"aarch64\"))] release_reclaimed_threads".to_owned()
    })?;

    const MASKED_ARM_REQUIREMENT: &str =
        "the aarch64 release must drop the reclaimed threads inside without_interrupts";
    let masked_mask = code_mask(masked_arm);
    let inside_mask = (|| {
        let masked_without = *code_offsets(masked_arm, &masked_mask, "without_interrupts(")
            .first()
            .filter(|_| {
                code_offsets(masked_arm, &masked_mask, "without_interrupts(").len() == 1
            })?;
        let masked_drops = code_offsets(masked_arm, &masked_mask, "drop(reclaimed_threads)");
        let masked_drop = *masked_drops.first().filter(|_| masked_drops.len() == 1)?;
        let masked_open = next_code(
            masked_arm,
            &masked_mask,
            masked_without + "without_interrupts".len(),
        )?;
        let masked_close = matching_paren(masked_arm, &masked_mask, masked_open)?;
        Some(masked_without < masked_drop && masked_drop < masked_close)
    })();
    if inside_mask != Some(true) {
        return Err(MASKED_ARM_REQUIREMENT.to_owned());
    }

    let unmasked_mask = code_mask(unmasked_arm);
    if !code_offsets(unmasked_arm, &unmasked_mask, "without_interrupts(").is_empty() {
        return Err(
            "the non-aarch64 release must not mask interrupts around the page-table teardown"
                .to_owned(),
        );
    }
    if code_offsets(unmasked_arm, &unmasked_mask, "drop(reclaimed_threads)").len() != 1 {
        return Err("the non-aarch64 release must free the reclaimed threads".to_owned());
    }
    Ok(())
}

fn validate_kernel_stack_release_mechanism(
    kernel_stack: &str,
    kernel_page_table: &str,
    scheduler: &str,
) -> Result<(), String> {
    check_kernel_stack_drop_release_order(kernel_stack)?;
    check_kernel_stack_batch_release_order(kernel_stack)?;
    check_kernel_stack_map_refusal_order(kernel_page_table)?;
    check_kernel_stack_allocator_live_guards(kernel_stack)?;
    check_reclaimed_threads_release_is_arch_scoped(scheduler)
}

#[test]
fn box_leak_box_new_census_is_empty_and_nonvacuous() {
    validate_box_leak_censuses(&rust_sources_below("kernel/src")).expect("Box::leak censuses");
}

#[test]
fn box_leak_box_new_census_rejects_a_sixth_site() {
    let sources = rust_sources_below("kernel/src");
    let sixth = with_synthetic_source(
        &sources,
        "kernel/src/synthetic_sixth_box_leak.rs",
        "fn sixth_box_leak() { let leaked = Box::leak(Box::new(6u8)); consume(leaked); }",
    );
    assert!(validate_box_leak_censuses(&sixth).is_err());
}

#[test]
fn kernel_stack_ownership_gate_launch_is_exact() {
    validate_kernel_stack_ownership_gate_launch(
        &repo_text("kernel/src/main.rs"),
        &repo_text("kernel/src/test_framework/registry.rs"),
    )
    .expect("kernel-stack ownership gate launch");
}

#[test]
fn kernel_stack_ownership_gate_launch_validator_rejects_missing_producers() {
    let main = repo_text("kernel/src/main.rs");
    let registry = repo_text("kernel/src/test_framework/registry.rs");
    let missing_x86 = main.replacen(
        "teardown::run_x86_kernel_stack_ownership_gate();",
        "teardown::run_x86_kernel_stack_ownership_gate_removed();",
        1,
    );
    assert_ne!(missing_x86, main, "x86 launch mutation applied");
    assert!(validate_kernel_stack_ownership_gate_launch(&missing_x86, &registry).is_err());

    let missing_aarch64 = registry.replacen(
        "func: crate::tracing::providers::teardown::kernel_stack_ownership_oracle_test",
        "func: crate::tracing::providers::teardown::kernel_stack_ownership_oracle_removed",
        1,
    );
    assert_ne!(missing_aarch64, registry, "aarch64 launch mutation applied");
    assert!(validate_kernel_stack_ownership_gate_launch(&main, &missing_aarch64).is_err());
}

#[test]
fn kernel_stack_release_ordering_is_structural() {
    validate_kernel_stack_release_mechanism(
        &repo_text("kernel/src/memory/kernel_stack.rs"),
        &repo_text("kernel/src/memory/kernel_page_table.rs"),
        &repo_text("kernel/src/task/scheduler.rs"),
    )
    .expect("kernel-stack release mechanism");
}

#[test]
fn kernel_stack_release_validator_rejects_unsafe_mutations() {
    let kernel_stack = repo_text("kernel/src/memory/kernel_stack.rs");
    let kernel_page_table = repo_text("kernel/src/memory/kernel_page_table.rs");
    let scheduler = repo_text("kernel/src/task/scheduler.rs");
    assert!(validate_kernel_stack_release_mechanism(&kernel_stack, &kernel_page_table, &scheduler).is_ok());

    let free_before_check = kernel_stack.replacen(
        "    fn drop(&mut self) {\n        if is_kernel_stack_slot_live(self.top.as_u64()) {",
        "    fn drop(&mut self) {\n        free_stack_slot(self.allocation);\n        if is_kernel_stack_slot_live(self.top.as_u64()) {",
        1,
    );
    assert_ne!(
        free_before_check, kernel_stack,
        "Drop order mutation applied"
    );
    assert!(validate_kernel_stack_release_mechanism(
        &free_before_check,
        &kernel_page_table,
        &scheduler,
    )
    .is_err());

    let frames_around_the_flush = kernel_stack.replacen(
        "    WindowStacks.release(allocation);\n",
        "    WindowStacks.release(allocation);\n    crate::memory::frame_allocator::deallocate_frame(frame_of(allocation));\n",
        1,
    );
    assert_ne!(
        frames_around_the_flush, kernel_stack,
        "frame return mutation applied"
    );
    assert!(validate_kernel_stack_release_mechanism(
        &frames_around_the_flush,
        &kernel_page_table,
        &scheduler,
    )
    .is_err());

    let batch_skips_the_drop = kernel_stack.replacen(
        "    for stack in stacks {\n        drop(stack);\n    }",
        "    for stack in stacks {\n        let stack = core::mem::ManuallyDrop::new(stack);\n        stack.return_slot();\n    }",
        1,
    );
    assert_ne!(
        batch_skips_the_drop, kernel_stack,
        "batch release mutation applied"
    );
    assert!(validate_kernel_stack_release_mechanism(
        &batch_skips_the_drop,
        &kernel_page_table,
        &scheduler,
    )
    .is_err());

    let map_before_refusal = kernel_page_table.replacen(
        "    if crate::memory::kernel_stack::is_kernel_stack_va(virt.as_u64())",
        "    pt[pt_index].set_frame(page_frame, flags);\n\n    if crate::memory::kernel_stack::is_kernel_stack_va(virt.as_u64())",
        1,
    );
    assert_ne!(
        map_before_refusal, kernel_page_table,
        "map order mutation applied"
    );
    assert!(validate_kernel_stack_release_mechanism(
        &kernel_stack,
        &map_before_refusal,
        &scheduler,
    )
    .is_err());

    let runtime_guard = "    if is_kernel_stack_slot_live(stack.top) {\n        KSTACK_LIVE_SLOT_REFUSALS.fetch_add(1, Ordering::Relaxed);\n        kstack_core::release(&mut WindowStacks, stack);\n        return Err(\"kernel-stack allocator selected a live slot\");\n    }";
    let debug_only = kernel_stack.replacen(
        runtime_guard,
        "    debug_assert!(!is_kernel_stack_slot_live(stack.top));",
        1,
    );
    assert_ne!(
        debug_only, kernel_stack,
        "allocator debug_assert mutation applied"
    );
    assert!(
        validate_kernel_stack_release_mechanism(&debug_only, &kernel_page_table, &scheduler,)
            .is_err()
    );

    // The shape the kernel now carries, reduced to the three functions this
    // check reads. Validating it first is the anti-vacuity half: every mutation
    // below is a single edit away from something that passes.
    let arch_scoped_release = r#"
        pub fn reclaim_terminated_threads() {
            let reclaimed_threads = without_interrupts(|| {
                let mut scheduler_lock = lock_scheduler();
                if let Some(scheduler) = scheduler_lock.as_mut() {
                    scheduler.reclaim_terminated_threads()
                } else {
                    alloc::vec::Vec::new()
                }
            });
            release_reclaimed_threads(reclaimed_threads);
        }

        #[cfg(target_arch = "aarch64")]
        fn release_reclaimed_threads(reclaimed_threads: alloc::vec::Vec<Box<Thread>>) {
            without_interrupts(|| {
                drop(reclaimed_threads);
            });
        }

        #[cfg(not(target_arch = "aarch64"))]
        fn release_reclaimed_threads(reclaimed_threads: alloc::vec::Vec<Box<Thread>>) {
            drop(reclaimed_threads);
        }
    "#;
    assert_eq!(
        validate_kernel_stack_release_mechanism(
            &kernel_stack,
            &kernel_page_table,
            arch_scoped_release,
        ),
        Ok(())
    );

    // The pre-#609 shape, one arm at a time: the aarch64 release freeing with
    // interrupts ENABLED is link 1 of the #609 chain and must be rejected.
    let unmasked_aarch64_release = arch_scoped_release.replacen(
        "            without_interrupts(|| {\n                drop(reclaimed_threads);\n            });",
        "            drop(reclaimed_threads);",
        1,
    );
    assert_ne!(
        unmasked_aarch64_release, arch_scoped_release,
        "aarch64 unmasked-release mutation applied"
    );
    assert_eq!(
        validate_kernel_stack_release_mechanism(
            &kernel_stack,
            &kernel_page_table,
            &unmasked_aarch64_release,
        ),
        Err(
            "the aarch64 release must drop the reclaimed threads inside without_interrupts"
                .to_owned()
        )
    );

    // And the converse: masking the x86_64 release puts an unbounded page-table
    // teardown inside a no-interrupt window for a race that arch does not have.
    let masked_x86_release = arch_scoped_release.replacen(
        "        fn release_reclaimed_threads(reclaimed_threads: alloc::vec::Vec<Box<Thread>>) {\n            drop(reclaimed_threads);\n        }",
        "        fn release_reclaimed_threads(reclaimed_threads: alloc::vec::Vec<Box<Thread>>) {\n            without_interrupts(|| {\n                drop(reclaimed_threads);\n            });\n        }",
        1,
    );
    assert_ne!(
        masked_x86_release, arch_scoped_release,
        "x86_64 masked-release mutation applied"
    );
    assert_eq!(
        validate_kernel_stack_release_mechanism(
            &kernel_stack,
            &kernel_page_table,
            &masked_x86_release,
        ),
        Err(
            "the non-aarch64 release must not mask interrupts around the page-table teardown"
                .to_owned()
        )
    );

    // Dropping one arm entirely leaves an arch with no release at all.
    let single_release = arch_scoped_release.replacen(
        "        #[cfg(not(target_arch = \"aarch64\"))]\n        fn release_reclaimed_threads(reclaimed_threads: alloc::vec::Vec<Box<Thread>>) {\n            drop(reclaimed_threads);\n        }",
        "",
        1,
    );
    assert_ne!(
        single_release, arch_scoped_release,
        "single-arm mutation applied"
    );
    assert!(validate_kernel_stack_release_mechanism(
        &kernel_stack,
        &kernel_page_table,
        &single_release,
    )
    .is_err());

    // The free must not run under the scheduler lock guard, on any arch.
    let drop_inside_guard_scope = r#"
        fn reclaim_terminated_threads() {
            without_interrupts(|| {
                let mut scheduler_lock = lock_scheduler();
                let reclaimed_threads = if let Some(scheduler) = scheduler_lock.as_mut() {
                    scheduler.reclaim_terminated_threads()
                } else {
                    alloc::vec::Vec::new()
                };
                drop(reclaimed_threads);
            });
        }

        #[cfg(target_arch = "aarch64")]
        fn release_reclaimed_threads(reclaimed_threads: alloc::vec::Vec<Box<Thread>>) {
            without_interrupts(|| {
                drop(reclaimed_threads);
            });
        }

        #[cfg(not(target_arch = "aarch64"))]
        fn release_reclaimed_threads(reclaimed_threads: alloc::vec::Vec<Box<Thread>>) {
            drop(reclaimed_threads);
        }
    "#;
    assert!(validate_kernel_stack_release_mechanism(
        &kernel_stack,
        &kernel_page_table,
        drop_inside_guard_scope,
    )
    .is_err());
}

/// The window-lock acquisitions in `kva.rs` outside its boot-time `init`
/// that are not inside an `arch_without_interrupts(...)` call. Core-proof
/// mutation legs are masked out of the code, as `code_mask` does for this
/// file's ratchets.
fn kva_window_locks_taken_unmasked(kva: &str) -> Vec<usize> {
    let mask = code_mask(kva);
    let masked: Vec<(usize, usize)> = code_offsets(kva, &mask, "arch_without_interrupts(")
        .into_iter()
        .filter_map(|at| {
            let open = at + "arch_without_interrupts".len();
            matching_paren(kva, &mask, open).map(|close| (open, close))
        })
        .collect();
    let init = code_offsets(kva, &mask, "pub fn init(").into_iter().next().and_then(|at| {
        let body = braced_block(kva, &mask, at)?;
        let start = kva[at..].find(body)? + at;
        Some((start, start + body.len()))
    });
    let mut unmasked = Vec::new();
    for name in ["lock", "try_lock"] {
        for at in method_call_offsets(kva, &mask, name) {
            let in_init = init.is_some_and(|(start, end)| at >= start && at < end);
            if !in_init && !masked.iter().any(|&(open, close)| at > open && at < close) {
                unmasked.push(at);
            }
        }
    }
    unmasked
}

#[test]
fn kernel_stack_window_lock_is_taken_with_interrupts_masked() {
    // E1-10: a kernel stack's drop takes the stack window's lock in `kva.rs`;
    // the ARM64 slot bitmap (`ARM64_STACK_BITMAP`, #632) is gone. A holder
    // preempted with interrupts on would leave a drop on the same CPU
    // spinning, masked, on the orphaned lock (#609), so each acquisition
    // outside the boot-time `init` is inside `arch_without_interrupts`.
    let kernel_stack = repo_text("kernel/src/memory/kernel_stack.rs");
    assert!(
        code_offsets(&kernel_stack, &code_mask(&kernel_stack), "ARM64_STACK_BITMAP").is_empty(),
        "the ARM64 kernel-stack slot bitmap is back"
    );
    let kva = repo_text("kernel/src/memory/kva.rs");
    let unmasked = kva_window_locks_taken_unmasked(&kva);
    assert!(unmasked.is_empty(), "kva.rs takes a window lock with interrupts enabled at {unmasked:?}");
    assert!(
        method_call_offsets(&kva, &code_mask(&kva), "lock").len() >= 3,
        "the census sees kva.rs's window locks"
    );
    let bare = kva.replacen(
        "    Some(crate::arch_without_interrupts(|| f(&mut windows.windows[id as usize].lock())))",
        "    Some(f(&mut windows.windows[id as usize].lock()))",
        1,
    );
    assert_ne!(bare, kva, "unmasked with_window mutation applied");
    assert_eq!(kva_window_locks_taken_unmasked(&bare).len(), 1);

    // The IrqSafeMutex half of #632, which the bitmap was: IrqSafeMutex is
    // sync::IrqSpinLock since E2.6a, its type and guard in sync/lock_core.rs
    // and the interrupt-state save and restore in sync/mod.rs (IrqState,
    // bound as KernelCpu::mask and ::restore).
    let lock_core = repo_text("kernel/src/sync/lock_core.rs");
    let sync_binding = repo_text("kernel/src/sync/mod.rs");

    let lock_core_mask = code_mask(&lock_core);
    let guard_drop = rendered_item_spans(&item_spans(&lock_core, &lock_core_mask))
        .into_iter()
        .find(|(_, _, path)| {
            path.contains("impl<T, C: LockCpu> Drop for IrqSpinLockGuard") && path.ends_with("::fn drop")
        })
        .map(|(open, close, _)| &lock_core[open..=close])
        .expect("IrqSpinLockGuard Drop body");
    let release = method_call_offsets(guard_drop, &code_mask(guard_drop), "unlock");
    assert_eq!(release.len(), 1, "guard Drop must explicitly release once");
    let restore = call_offsets(guard_drop, &code_mask(guard_drop), "restore")
        .into_iter()
        .next()
        .expect("guard Drop restores the saved interrupt state");
    assert!(
        release[0] < restore,
        "the inner mutex guard must be released before DAIF is restored"
    );
    let restore_state = function_body(&sync_binding, "restore");
    assert!(
        restore_state.contains("msr daif, {}"),
        "the aarch64 restore path must restore the saved DAIF"
    );
    assert!(
        function_body(&sync_binding, "mask").contains("IrqState::save_and_mask()"),
        "the kernel's lock mask must be IrqState::save_and_mask"
    );

    let save_and_mask = function_body(&sync_binding, "save_and_mask");
    let save = save_and_mask.find("mrs {}, daif").expect("lock saves DAIF");
    let mask_irq = save_and_mask
        .find("msr daifset, #3")
        .expect("lock masks IRQ and FIQ before acquisition");
    let irq_impl = lock_core
        .find("impl<T, C: LockCpu> IrqSpinLock<T, C>")
        .expect("IrqSpinLock implementation");
    let acquire = function_body(&lock_core[irq_impl..], "lock");
    assert!(
        save < mask_irq,
        "DAIF save must precede IRQ and FIQ masking"
    );
    assert!(
        acquire.find("C::mask()").expect("interrupt-state acquisition")
            < code_offsets(&acquire, &code_mask(&acquire), "raw.lock")
                .into_iter()
                .next()
                .expect("inner lock acquisition"),
        "DAIF save and IRQ/FIQ masking must precede the inner lock acquisition"
    );
}

#[test]
fn drop_body_static_locks_are_irqsafe_by_derived_census() {
    let sources = rust_sources_below("kernel/src");
    validate_drop_static_locks_are_irq_safe(&sources)
        .unwrap_or_else(|failures| panic!("{}", failures.join("\n")));

    let irq_mutex_definitions: usize = sources
        .iter()
        .map(|(_, source)| {
            code_offsets(source, &code_mask(source), "struct IrqSpinLock<T, C: LockCpu>").len()
        })
        .sum();
    let irq_guard_definitions: usize = sources
        .iter()
        .map(|(_, source)| {
            code_offsets(
                source,
                &code_mask(source),
                "struct IrqSpinLockGuard<'a, T, C: LockCpu>",
            )
            .len()
        })
        .sum();
    assert_eq!(
        (irq_mutex_definitions, irq_guard_definitions),
        (1, 1),
        "the irqsave invariant must have exactly one mutex and guard type"
    );
    // Since E2.6a IrqSafeMutex is sync::IrqSpinLock under its earlier name.
    assert!(
        source(&sources, "kernel/src/irq_safe_mutex.rs")
            .contains("crate::sync::{IrqSpinLock as IrqSafeMutex, IrqSpinLockGuard as IrqSafeMutexGuard}"),
        "IrqSafeMutex must be sync::IrqSpinLock"
    );

    let lock_core = source(&sources, "kernel/src/sync/lock_core.rs");
    let irq_mutex_impl = lock_core
        .find("impl<T, C: LockCpu> IrqSpinLock<T, C>")
        .expect("IrqSpinLock implementation");
    let lock = function_body(&lock_core[irq_mutex_impl..], "lock");
    let save_and_mask = call_offsets(lock, &code_mask(lock), "mask");
    let inner_lock = method_call_offsets(lock, &code_mask(lock), "lock");
    assert_eq!(
        (save_and_mask.len(), inner_lock.len()),
        (1, 1),
        "IrqSpinLock::lock must mask once and acquire its inner lock once"
    );
    assert!(
        save_and_mask[0] < inner_lock[0],
        "IrqSpinLock::lock must mask interrupts before the inner acquisition"
    );

    let irq_guard_drop = lock_core
        .find("impl<T, C: LockCpu> Drop for IrqSpinLockGuard")
        .map(|offset| function_body(&lock_core[offset..], "drop"))
        .expect("IrqSpinLockGuard Drop implementation");
    let release = method_call_offsets(irq_guard_drop, &code_mask(irq_guard_drop), "unlock");
    let restore = call_offsets(irq_guard_drop, &code_mask(irq_guard_drop), "restore");
    assert_eq!(
        (release.len(), restore.len()),
        (1, 1),
        "IrqSpinLockGuard::drop must release once and restore once"
    );
    assert!(
        release[0] < restore[0],
        "IrqSpinLockGuard must release the inner lock before restoring interrupts"
    );

    let synthetic = with_synthetic_source(
        &sources,
        "kernel/src/synthetic_drop_lock.rs",
        r#"
        static SYNTHETIC_DROP_LOCK: spin::Mutex<()> = spin::Mutex::new(());
        struct SyntheticDropGuard;
        impl Drop for SyntheticDropGuard {
            fn drop(&mut self) {
                let _guard = SYNTHETIC_DROP_LOCK.lock();
            }
        }
        "#,
    );
    assert!(
        validate_drop_static_locks_are_irq_safe(&synthetic).is_err(),
        "a newly introduced bare static lock in any Drop body must fail the derived census"
    );
}

const REQUIRED_DEFERRED_RECLAMATION_CALLS: [&str; 3] = [
    "drain_deferred_fault_sigsegv_exits",
    "reclaim_deferred_process_resources",
    "reclaim_terminated_threads",
];

/// Count anchor for the total number of operations in `run_deferred_reclamation`.
///
/// The named census below proves the three teardown operations are each present
/// exactly once; this anchor is what stops a FOURTH operation from being added
/// to the idle-path reclamation sequence without anyone deciding to. Bumping it
/// is the deliberate act of adding work to that sequence — review note N3, whose
/// defect was that the round-1 rewrite of this test dropped the total bound and
/// let two new calls in silently.
const EXPECTED_DEFERRED_RECLAMATION_STATEMENTS: usize = 5;

fn validate_run_deferred_reclamation_census(context_switch: &str) -> Result<(), String> {
    let reclamation = function_body(context_switch, "run_deferred_reclamation");
    let reclamation_mask = code_mask(reclamation);
    for reclamation_call in REQUIRED_DEFERRED_RECLAMATION_CALLS {
        let count = call_offsets(reclamation, &reclamation_mask, reclamation_call).len();
        if count != 1 {
            return Err(format!(
                "run_deferred_reclamation must call {reclamation_call} exactly once, found {count}"
            ));
        }
    }
    // Accept only the direct statement sequence, ignoring comments and spacing.
    // Brace depth alone misses expression closures and early returns.
    let code: String = reclamation.char_indices()
        .filter(|(offset, character)| reclamation_mask[*offset] && !character.is_whitespace())
        .map(|(_, character)| character)
        .collect();
    let expected = concat!(
        "{drain_asm_resume_pc_refusals();emit_resume_pc_census_if_due();",
        "crate::task::process_task::drain_deferred_fault_sigsegv_exits();",
        "crate::task::process_task::reclaim_deferred_process_resources();",
        "crate::task::scheduler::reclaim_terminated_threads();}",
    );
    if code.get(code.find('{').unwrap_or(code.len())..) != Some(expected) {
        return Err("reclamation must be the direct, unconditional drain sequence".into());
    }
    let statements = reclamation
        .char_indices()
        .filter(|(offset, character)| {
            *character == ';' && reclamation_mask.get(*offset).copied().unwrap_or(false)
        })
        .count();
    if statements != EXPECTED_DEFERRED_RECLAMATION_STATEMENTS {
        return Err(format!(
            "run_deferred_reclamation must contain exactly {EXPECTED_DEFERRED_RECLAMATION_STATEMENTS} operations, found {statements}"
        ));
    }
    Ok(())
}

#[test]
fn aarch64_reclamation_stays_outside_the_masked_scheduler_window() {
    let context_switch = repo_text("kernel/src/arch_impl/aarch64/context_switch.rs");
    assert_eq!(validate_run_deferred_reclamation_census(&context_switch), Ok(()));

    let schedule = function_body(&context_switch, "schedule_from_kernel");
    let schedule_mask = code_mask(schedule);
    for reclamation in REQUIRED_DEFERRED_RECLAMATION_CALLS
        .into_iter()
        .chain(core::iter::once("run_deferred_reclamation"))
    {
        assert!(
            call_offsets(schedule, &schedule_mask, reclamation).is_empty(),
            "schedule_from_kernel must not call {reclamation}"
        );
    }

    let idle = function_body(&context_switch, "idle_loop_arm64");
    let idle_mask = code_mask(idle);
    let loop_offset = identifier_offsets(idle, &idle_mask, "loop")
        .into_iter()
        .next()
        .expect("idle loop body");
    let loop_body = braced_block(idle, &idle_mask, loop_offset).expect("matched idle loop body");
    let reclaim_calls = call_offsets(
        loop_body,
        &code_mask(loop_body),
        "run_deferred_reclamation",
    );
    assert_eq!(
        reclaim_calls.len(),
        1,
        "idle_loop_arm64 must reclaim exactly once per loop iteration"
    );
    let mask_offsets: Vec<_> = loop_body.match_indices("msr daifset, #0xf").collect();
    assert_eq!(
        mask_offsets.len(),
        1,
        "the idle loop must retain one all-masked window entry"
    );
    assert!(
        reclaim_calls[0] < mask_offsets[0].0,
        "idle reclamation must remain textually before the all-masked window"
    );
    // A dispatch restarts this loop at the top and does not save it, so a drain
    // that a switch cut short would lose the fatal exits it had taken.
    let code: String = loop_body.char_indices()
        .filter(|(offset, character)| code_mask(loop_body)[*offset] && !character.is_whitespace())
        .map(|(_, character)| character)
        .collect();
    assert!(
        code.contains(concat!(
            "crate::per_cpu_aarch64::preemption_hold();run_deferred_reclamation();",
            "crate::per_cpu_aarch64::preemption_release();",
        )),
        "the idle loop must keep its CPU while it reclaims"
    );
}

#[test]
fn deferred_reclamation_census_rejects_each_missing_teardown_operation() {
    let context_switch = repo_text("kernel/src/arch_impl/aarch64/context_switch.rs");
    let reclamation = function_body(&context_switch, "run_deferred_reclamation");
    let reclamation_start = context_switch
        .find(reclamation)
        .expect("run_deferred_reclamation body offset");
    for reclamation_call in REQUIRED_DEFERRED_RECLAMATION_CALLS {
        let call = format!("{reclamation_call}();");
        let call_in_body = reclamation
            .find(&call)
            .unwrap_or_else(|| panic!("{reclamation_call} mutation anchor"));
        let mut mutant = context_switch.clone();
        mutant.replace_range(
            reclamation_start + call_in_body..reclamation_start + call_in_body + call.len(),
            "",
        );
        assert!(
            validate_run_deferred_reclamation_census(&mutant).is_err(),
            "removing {reclamation_call} must fail the reclamation census"
        );
    }
}

#[test]
fn deferred_reclamation_census_rejects_an_added_operation() {
    let context_switch = repo_text("kernel/src/arch_impl/aarch64/context_switch.rs");
    assert_eq!(validate_run_deferred_reclamation_census(&context_switch), Ok(()));

    let reclamation = function_body(&context_switch, "run_deferred_reclamation");
    let reclamation_start = context_switch
        .find(reclamation)
        .expect("run_deferred_reclamation body offset");
    let anchor = reclamation
        .find("reclaim_terminated_threads")
        .expect("reclamation mutation anchor");
    let mut mutant = context_switch.clone();
    mutant.insert_str(
        reclamation_start + anchor,
        "reclaim_additional_resources();\n    crate::task::scheduler::",
    );
    assert!(
        validate_run_deferred_reclamation_census(&mutant).is_err(),
        "the census must reject an operation added to the idle reclamation sequence"
    );
}

// These handoffs reach the scheduler with a published blocked state. The
// first two test it on entry to the switch, and completion publishes it
// itself after releasing the baseline.
const BLOCKED_HANDOFFS: [(&str, &str, &str); 3] = [
    ("kernel/src/lib.rs", "arch_halt_while_blocked", "if!wait_state.0{"),
    ("kernel/src/task/waitqueue.rs", "switch_while_blocked", "if!current_still_blocked(){break;}"),
    ("kernel/src/task/completion.rs", "sleep", "sched.block_current_for_io_with_timeout("),
];

fn validate_external_schedule_reclamation(sources: &[(String, String)]) -> Result<(), String> {
    for (path, name, state) in BLOCKED_HANDOFFS {
        let body = function_body(source(sources, path), name);
        let mask = code_mask(body);
        let calls = call_offsets(body, &mask, "schedule_from_kernel");
        if calls.len() != 1 || !normalized_code(&body[..calls[0]]).replace(' ', "").contains(state) {
            return Err(format!("{name} must switch exactly once after its blocked-state check or publication"));
        }
        if !call_offsets(body, &mask, "run_deferred_reclamation").is_empty() {
            return Err(format!("{name}: blocked waits must save before teardown"));
        }
    }

    let mut paired_sites = 0;
    for (path, source) in sources {
        if path == "kernel/src/arch_impl/aarch64/context_switch.rs" {
            continue;
        }
        let mask = code_mask(source);
        for offset in call_offsets(source, &mask, "schedule_from_kernel") {
            if BLOCKED_HANDOFFS.iter().any(|(file, name, _)| {
                path == file && {
                    let body = function_body(source, name);
                    let start = source.find(body).expect("blocked handoff body");
                    (start..start + body.len()).contains(&offset)
                }
            }) {
                continue;
            }
            // BreenFS can still own sleepable mount exclusion at this yield.
            // Reclaiming a process there can re-enter the same filesystem.
            if path == "kernel/src/fs/breenfs/preempt.rs" {
                let body = function_body(source, "schedule");
                let start = source.find(body).expect("BreenFS schedule body");
                if (start..start + body.len()).contains(&offset) {
                    if !call_offsets(body, &code_mask(body), "run_deferred_reclamation").is_empty() {
                        return Err("BreenFS must yield without reclaiming under mount exclusion".into());
                    }
                    continue;
                }
            }
            // Component C can inject a stimulus in the otherwise adjacent gap.
            let cleaned = source.replace(
                "#[cfg(feature = \"coreproof_component_c\")]\n    crate::proof_point!(PreDispatchMask);",
                "",
            );
            let removed = source.len() - cleaned.len();
            let offset = if removed > 0 && source.find("crate::proof_point!(PreDispatchMask);").unwrap() < offset {
                offset - removed
            } else {
                offset
            };
            if !call_is_immediately_preceded_by(&cleaned, &code_mask(&cleaned), offset, "run_deferred_reclamation") {
                return Err(format!("{path}: external scheduler callers must immediately reclaim unless blocked"));
            }
            paired_sites += 1;
        }
    }
    if paired_sites == 0 {
        return Err("no non-blocked scheduler callers found".into());
    }
    Ok(())
}

#[test]
fn external_schedule_from_kernel_calls_keep_reclamation_off_blocked_handoffs() {
    assert_eq!(validate_external_schedule_reclamation(rust_sources_below("kernel/src")), Ok(()));
}

#[test]
fn deferred_reclamation_rejects_conditional_drains_and_early_returns() {
    let source = repo_text("kernel/src/arch_impl/aarch64/context_switch.rs");
    let body = function_body(&source, "run_deferred_reclamation");
    let start = source.find(body).expect("reclamation body");
    let mutations = [
        format!("{} }}", body.replacen('{', "{ if false {", 1)),
        body.replacen("drain_asm_resume_pc_refusals()", "flag.then(|| drain_asm_resume_pc_refusals())", 1),
        body.replacen('{', "{ if c { return }", 1),
    ];
    for mutation in mutations {
        let mut mutant = source.clone();
        mutant.replace_range(start..start + body.len(), &mutation);
        assert!(validate_run_deferred_reclamation_census(&mutant).is_err(), "accepted {mutation}");
    }
}

#[test]
fn blocked_handoff_validation_rejects_removal_movement_and_teardown() {
    let sources = rust_sources_below("kernel/src");
    let source = repo_text("kernel/src/lib.rs");
    let call = "arch_impl::aarch64::context_switch::schedule_from_kernel();";
    let mutations = [
        source.replacen(call, "", 1),
        format!("{}\nfn moved_handoff() {{ {call} }}", source.replacen(call, "", 1)),
        source.replacen(call, &format!("arch_impl::aarch64::context_switch::run_deferred_reclamation(); {call}"), 1),
    ];
    for mutant in mutations {
        let sources = with_replaced_source(sources, "kernel/src/lib.rs", mutant);
        assert!(validate_external_schedule_reclamation(&sources).is_err());
    }
}

/// DEBT-4 (ii). The removal routes through the two-event join on **both**
/// arches, and no call site outside the join and the named exempt classes
/// reaches the row destructor.
///
/// Two censuses, occurrence-based, and one rule between them: the destructor's
/// caller set contains no live reap, and the reap arm's caller set contains
/// every one of them — `syscall/wait.rs::complete_wait`, which both arches
/// dispatch wait4 and waitid to, and the exit path's reap for a parent that
/// declines zombies. DEBT-4's "x86 bypasses the gate" was an evidence problem,
/// not a missing edit; this is the evidence.
///
/// The exempt classes are named, not inferred:
///
/// * **class 2 — creation-failure retire** (`hold_init_publication`,
///   `sys_spawn`'s Window-3 arm): the row was never reaped and will never be
///   retired, so the join would strand it. `sys_spawn`'s arm fires when the
///   child's main thread was never published to the scheduler — the same
///   shape as `hold_init_publication`'s own failure arm, just for a spawned
///   child instead of init.
/// * **class 4 — the `p1_row_epoch_gate` harness**: it inserts a row and removes
///   it in the next statement to observe `ROW_REMOVAL_EPOCH`; under the join it
///   would both strand a tombstone and stop bumping the epoch, silently
///   disarming P1's parked-reclaimer gate.
/// * **class 3 — the nineteen in-kernel oracle callers** in `teardown.rs`: per-site
///   dispositions live in the PR body. All nineteen stay on the unconditional
///   destructor because none of their fixture rows has a retirement event to
///   join against inside the oracle's own measurement window. claim-lint:ok:
///   19 of 19 class-3 calls are counted in `ROW_DESTRUCTOR_CALLS`.
#[test]
fn debt4_row_removal_routes_through_the_join_on_both_arches() {
    let sources = rust_sources_below("kernel/src");
    let mut failures = Vec::new();

    record(
        &mut failures,
        "row destructor caller census changed",
        validate_census(
            &census(&sources, |source, mask| {
                method_call_offsets(source, mask, "remove_process")
            }),
            ROW_DESTRUCTOR_CALLS,
        ),
    );
    record(
        &mut failures,
        "join reap-arm caller census changed",
        validate_census(
            &census(&sources, |source, mask| {
                method_call_offsets(source, mask, "reap_row")
            }),
            JOIN_REAP_ARM_CALLS,
        ),
    );
    record(
        &mut failures,
        "join retire-arm caller census changed",
        validate_census(
            &census(&sources, |source, mask| {
                method_call_offsets(source, mask, "retire_row")
            }),
            JOIN_RETIRE_ARM_CALLS,
        ),
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));

    // Anti-vacuity, two independent mutations applied singly.

    // Mutation 1: an unjoined destructor call added on a live reap path.
    let wait = source(&sources, "kernel/src/syscall/wait.rs");
    let unjoined_destructor = wait.replacen(
        "        drop(evicted);",
        "        manager_unjoined_probe.remove_process(child_pid);\n        drop(evicted);",
        1,
    );
    assert_ne!(unjoined_destructor, wait, "unjoined-destructor mutation anchor");
    let unjoined_destructor =
        with_replaced_source(&sources, "kernel/src/syscall/wait.rs", unjoined_destructor);
    let unjoined_failures = validate_census(
        &census(&unjoined_destructor, |source, mask| {
            method_call_offsets(source, mask, "remove_process")
        }),
        ROW_DESTRUCTOR_CALLS,
    )
    .expect_err("an unjoined destructor call on a live reap path escaped the census");
    assert_eq!(
        unjoined_failures,
        ["+ kernel/src/syscall/wait.rs :: fn complete_wait  (1 occurrences, expected none)"]
    );

    // Mutation 2: the join's reap arm deleted.
    let deleted_reap_arm = wait.replacen(
        "                match manager.reap_row(child_pid, reaper, exit_code) {",
        "                match manager.reap_row_disabled(child_pid, reaper, exit_code) {",
        1,
    );
    assert_ne!(deleted_reap_arm, wait, "deleted-reap-arm mutation anchor");
    let deleted_reap_arm =
        with_replaced_source(&sources, "kernel/src/syscall/wait.rs", deleted_reap_arm);
    let deleted_failures = validate_census(
        &census(&deleted_reap_arm, |source, mask| {
            method_call_offsets(source, mask, "reap_row")
        }),
        JOIN_REAP_ARM_CALLS,
    )
    .expect_err("a deleted reap arm escaped the census");
    assert_eq!(
        deleted_failures,
        ["- kernel/src/syscall/wait.rs :: fn complete_wait  (expected 1, found none)"]
    );
}

/// P6a condition C8 and the #609 lesson: the retire arm's PM acquisition must
/// never migrate into a masked window or a window that already holds the
/// deferred-reclaim queue, and the `Process` destructor it can trigger must run
/// after the guard is released.
///
/// This is the one lock-order hazard the phase introduces. It adds no lock
/// *edge* — `live_row_names_root` already takes PM one step earlier in the same
/// drain iteration — but it is the first time the drain path can drop a row.
#[test]
fn p6a_retire_arm_stays_outside_masked_and_queue_held_windows() {
    let process_task = repo_text("kernel/src/task/process_task.rs");
    let drain = function_body(&process_task, "reclaim_deferred_process_resources_for_pass");
    let mask = code_mask(drain);

    let retire_calls = call_offsets(drain, &mask, "retire_row");
    assert_eq!(
        retire_calls.len(),
        1,
        "the drain must contain exactly one retire arm"
    );

    // Neither the retire arm nor its PM acquisition may live inside an
    // interrupt-masked closure.
    for offset in call_offsets(drain, &mask, "arch_without_interrupts") {
        let block = braced_block(drain, &mask, offset).expect("masked closure body");
        assert!(
            !block.contains("retire_row"),
            "the retire arm migrated into a masked window"
        );
        assert!(
            !block.contains("crate::process::manager()"),
            "the retire arm's PM acquisition migrated into a masked window"
        );
    }

    // Between taking PM and dropping the evicted row, the drain touches no queue
    // lock: PM is never held across the loop's next PENDING acquisition.
    let acquisition = drain
        .find("let mut manager_guard = crate::process::manager();")
        .expect("retire-arm PM acquisition");
    let release = drain[acquisition..]
        .find("drop(evicted);")
        .expect("retire-arm row drop");
    let window = &drain[acquisition..acquisition + release];
    for forbidden in [
        "PENDING_PROCESS_RECLAIMS",
        "PARKED_PROCESS_RECLAIMS",
        ".lock()",
        ".try_lock()",
        "arch_without_interrupts",
    ] {
        assert!(
            !window.contains(forbidden),
            "the retire arm's PM window gained {forbidden}"
        );
    }

    // The row destructor runs after the guard: the evicted row is bound under PM
    // and dropped outside it.
    assert!(
        window.contains("evicted =\n                                manager.retire_row(")
            || window.contains("evicted = manager.retire_row("),
        "the retire arm must hand the removed row back rather than drop it under PM"
    );
    assert!(
        drain[acquisition..acquisition + release].matches('}').count() >= 2,
        "the retire arm's PM guard must be scoped and released before the row is dropped"
    );

    // The abandon path settles the same latch and declines rather than
    // re-entering PM, so a violated enqueue contract is a counted leak and never
    // a deadlock (P6a condition C2, path (c)).
    let abandon = function_body(&process_task, "settle_abandoned_retirement");
    assert!(
        abandon.contains("process_manager_held_on_current_cpu()"),
        "the abandon-path settle must decline when PM is already held"
    );
    assert!(
        abandon.contains("retire_row") && abandon.contains("drop(evicted);"),
        "the abandon-path settle must use the retire arm and drop the row outside PM"
    );
    let reclaim_queue = repo_text("kernel/src/task/reclaim_queue.rs");
    let push = function_body(&reclaim_queue, "push_pending_or_abandon");
    assert!(
        push.contains("RECLAIM_ABANDONED_UNQUEUED") && push.contains("settle_abandoned_retirement"),
        "an abandoned reclaim must be counted and must settle its row"
    );

    // Mutation: the retire arm moved inside the masked queue closure.
    let migrated = process_task.replacen(
        "        let reclaim = crate::arch_without_interrupts(|| {\n            let mut pending = PENDING_PROCESS_RECLAIMS.lock();",
        "        let reclaim = crate::arch_without_interrupts(|| {\n            let mut pending = PENDING_PROCESS_RECLAIMS.lock();\n            let _ = crate::process::manager();",
        1,
    );
    assert_ne!(migrated, process_task, "masked-window mutation anchor");
    let migrated_drain =
        function_body(&migrated, "reclaim_deferred_process_resources_for_pass").to_owned();
    let migrated_mask = code_mask(&migrated_drain);
    let migrated_masked_windows: Vec<_> =
        call_offsets(&migrated_drain, &migrated_mask, "arch_without_interrupts")
            .into_iter()
            .filter_map(|offset| braced_block(&migrated_drain, &migrated_mask, offset))
            .filter(|block| block.contains("crate::process::manager()"))
            .collect();
    assert_eq!(
        migrated_masked_windows.len(),
        1,
        "a PM acquisition moved into the masked queue window must be visible to this ratchet"
    );
}

fn validate_production_tombstone_census(
    provider: &str,
    procfs_trace: &str,
    x86_main: &str,
    arm_main: &str,
    strand_oracle: &str,
    x86_handlers: &str,
) -> Result<(), ()> {
    let marker = "pub fn emit_tombstone_census";
    let declaration = provider.find(marker).ok_or(())?;
    let prefix_start = provider[..declaration]
        .rfind('}')
        .map(|offset| offset + 1)
        .unwrap_or(0);
    if provider[prefix_start..declaration].contains("boot_tests") {
        return Err(());
    }
    let body = function_body(provider, "emit_tombstone_census");
    for required in [
        "TOMBSTONE_RESIDENT",
        "TOMBSTONE_REMOVED",
        "TOMBSTONE_JOIN_REAP_SECOND",
        "TOMBSTONE_JOIN_RETIRE_SECOND",
        "RECLAIM_ABANDONED_UNQUEUED",
        "[TOMBSTONE_CENSUS:",
    ] {
        if !body.contains(required) {
            return Err(());
        }
    }
    if emissions(&body) != 1
        || !function_body(procfs_trace, "generate_counters").contains("emit_tombstone_census();")
        || !function_body(x86_main, "kernel_main_on_kernel_stack_checked")
            .contains("emit_tombstone_census();")
        || !function_body(arm_main, "kernel_main").contains("emit_tombstone_census();")
        || !function_body(strand_oracle, "report_strand").contains("emit_tombstone_census();")
    {
        return Err(());
    }
    // Review finding B2: the x86 post-userspace samples, and there are two
    // because one cannot carry both halves of the claim. The completion reporter runs
    // when the last userspace thread is gone and measures the gauge nonzero on
    // the four real rows the live reaps just claimed; the idle-loop sample is
    // taken a fixed settle later and measures retention at quiesce. Every other
    // x86 census site fires before a user process exists, so without these the
    // arch's retention claim rests on samples taken before any row was reaped.
    if !function_body(x86_handlers, "report_userspace_completion").contains("emit_tombstone_census();") {
        return Err(());
    }
    Ok(())
}

fn validate_x86_settled_tombstone_census(
    provider: &str,
    idle: &str,
    allocator: &str,
) -> Result<(), ()> {
    let body = function_body(provider, "x86_settled_tombstone_census");
    for required in [
        "USERSPACE_TEST_COMPLETE",
        "SETTLE_MS",
        "boot_reclaim_queue_census()",
        "x86_settled_kstack_leak_census();",
        "[TOMBSTONE_QUIESCE:",
        "TOMBSTONE_RESIDENT.aggregate()",
        "TOMBSTONE_REMOVED.aggregate()",
    ] {
        if !body.contains(required) {
            return Err(());
        }
    }
    // The sample must be unconditional once the backstop has elapsed: a census
    // that only prints when the gauge already reads zero cannot fail, and the
    // gate literal it feeds would be self-fulfilling. Nothing before the emit
    // may read the gauge.
    let emit = body.find("serial_println!").ok_or(())?;
    if body[..emit].contains("TOMBSTONE_RESIDENT") {
        return Err(());
    }
    if !function_body(idle, "idle_loop").contains("x86_settled_tombstone_census();") {
        return Err(());
    }
    let kstack_body = function_body(provider, "x86_settled_kstack_leak_census");
    for required in [
        "KSTACK_QUIESCE_LEAK_EMITTED",
        "kernel_stack_quiesce_baseline_outstanding()",
        "kernel_stack_pool_counters()",
        "[KSTACK_QUIESCE_LEAK:",
        "leaked",
        "x86 only",
        "aarch64",
    ] {
        if !kstack_body.contains(required) {
            return Err(());
        }
    }
    // #661 F2 anti-vacuity. `leaked` can only ever be nonzero while the watched
    // window is open, and the window is exactly the ownership gate's stress
    // window. If the gate stops opening it, every watch bit stays clear, the
    // census reads zero for a kernel that never looked, and the gate's literal
    // `leaked=0` pin passes vacuously — the failure mode a census pinned to a
    // constant is most exposed to.
    let gate_body = function_body(provider, "run_x86_kernel_stack_ownership_gate");
    if !gate_body.contains("kernel_stack_quiesce_start_watch();")
        || !gate_body.contains("kernel_stack_quiesce_stop_watch();")
    {
        return Err(());
    }
    if !function_body(allocator, "kernel_stack_quiesce_start_watch")
        .contains("KSTACK_QUIESCE_WATCH_ACTIVE")
    {
        return Err(());
    }
    // A leak is the intersection of two facts: the slot is still live, and it was
    // allocated inside the window. Either half alone is not a leak, so the count
    // has to read both bitmaps.
    let leaked_body = function_body(allocator, "kernel_stack_quiesce_leaked_slots");
    let intersected = leaked_body
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("")
        .contains("&watched.load(");
    if !leaked_body.contains("STACK_BITMAP")
        || !leaked_body.contains("KSTACK_QUIESCE_WATCH_BITMAP")
        || !leaked_body.contains("count_ones()")
        || !intersected
    {
        return Err(());
    }
    // The watch is only populated and cleared from the allocator's own cohort
    // hooks; without those it is an empty bitmap that nothing ever sets.
    if !function_body(allocator, "cohort_note_allocation").contains("quiesce_note_allocation(index)")
        || !function_body(allocator, "cohort_note_return")
            .contains("quiesce_note_owned_or_returned(index)")
    {
        return Err(());
    }
    Ok(())
}

/// P6a gate extras (b) and (f) need a **production** reader, not a fixture one:
/// `TOMBSTONE_RESIDENT` has to be observably nonzero while a real workload is
/// reaping children and back to zero once the drain has retired them. The census
/// rides the root-custody summary's three call sites — both boot paths and the
/// heartbeat's cold procfs read — so it repeats as the run progresses.
#[test]
fn production_boot_and_heartbeat_emit_the_tombstone_census() {
    let provider = repo_text("kernel/src/tracing/providers/teardown.rs");
    let procfs_trace = repo_text("kernel/src/fs/procfs/trace.rs");
    let x86_main = repo_text("kernel/src/main.rs");
    let arm_main = repo_text("kernel/src/main_aarch64.rs");
    let strand_oracle = repo_text("kernel/src/task/strand_oracle.rs");
    let x86_handlers = repo_text("kernel/src/syscall/handlers.rs");
    assert_eq!(
        validate_production_tombstone_census(
            &provider,
            &procfs_trace,
            &x86_main,
            &arm_main,
            &strand_oracle,
            &x86_handlers
        ),
        Ok(())
    );

    // Anti-vacuity: an emitter that only exists in the boot-test profile proves
    // nothing about the production drain, and neither does one the heartbeat
    // never calls.
    let boot_tests_only = provider.replacen(
        "pub fn emit_tombstone_census",
        "#[cfg(feature = \"boot_tests\")]\npub fn emit_tombstone_census",
        1,
    );
    assert_ne!(boot_tests_only, provider, "boot-tests-only mutation anchor");
    assert_eq!(
        validate_production_tombstone_census(
            &boot_tests_only,
            &procfs_trace,
            &x86_main,
            &arm_main,
            &strand_oracle,
            &x86_handlers
        ),
        Err(())
    );

    let heartbeat_dropped = procfs_trace.replacen(
        "    crate::tracing::providers::teardown::emit_tombstone_census();\n",
        "",
        1,
    );
    assert_ne!(heartbeat_dropped, procfs_trace, "heartbeat mutation anchor");
    assert_eq!(
        validate_production_tombstone_census(
            &provider,
            &heartbeat_dropped,
            &x86_main,
            &arm_main,
            &strand_oracle,
            &x86_handlers
        ),
        Err(())
    );

    // The periodic reporter is the leg that makes the census a *mid-run*
    // observation rather than a boot-time snapshot of zeros; losing it is red.
    let periodic_dropped = strand_oracle.replacen(
        "    crate::tracing::providers::teardown::emit_tombstone_census();\n",
        "",
        1,
    );
    assert_ne!(periodic_dropped, strand_oracle, "periodic-report mutation anchor");
    assert_eq!(
        validate_production_tombstone_census(
            &provider,
            &procfs_trace,
            &x86_main,
            &arm_main,
            &periodic_dropped,
            &x86_handlers
        ),
        Err(())
    );

    // The settled x86 sample, its idle-loop driver, and the property that makes
    // it capable of failing: it emits whatever it reads.
    let idle = repo_text("kernel/src/interrupts/context_switch.rs");
    let allocator = repo_text("kernel/src/memory/kernel_stack.rs");
    assert_eq!(
        validate_x86_settled_tombstone_census(&provider, &idle, &allocator),
        Ok(())
    );

    let idle_call_dropped = idle.replacen(
        "        crate::tracing::providers::teardown::x86_settled_tombstone_census();\n",
        "",
        1,
    );
    assert_ne!(idle_call_dropped, idle, "idle-loop census mutation anchor");
    assert_eq!(
        validate_x86_settled_tombstone_census(&provider, &idle_call_dropped, &allocator),
        Err(())
    );

    // #661 F2. The two mutations that would leave the quiesce-leak census
    // structurally present and permanently blind: the gate stops opening the
    // watched window, and the count stops intersecting the watch with the live
    // slot bitmap. Both read `leaked=0` on every boot, which is precisely what
    // the gate pins, so neither can be caught by the gate itself.
    let watch_never_opened = provider.replacen(
        "    crate::memory::kernel_stack::kernel_stack_quiesce_start_watch();\n",
        "",
        1,
    );
    assert_ne!(watch_never_opened, provider, "watch-open mutation anchor");
    assert_eq!(
        validate_x86_settled_tombstone_census(&watch_never_opened, &idle, &allocator),
        Err(())
    );

    let watch_ignored = allocator.replacen(
        "(current.load(Ordering::Acquire) & watched.load(Ordering::Acquire)).count_ones() as u64",
        "current.load(Ordering::Acquire).count_ones() as u64",
        1,
    );
    assert_ne!(watch_ignored, allocator, "watch-intersection mutation anchor");
    assert_eq!(
        validate_x86_settled_tombstone_census(&provider, &idle, &watch_ignored),
        Err(())
    );

    let gauge_gated = provider.replacen(
        "    if EMITTED.swap(true, Ordering::Relaxed) {\n        return;\n    }",
        "    if EMITTED.swap(true, Ordering::Relaxed) {\n        return;\n    }\n    if TOMBSTONE_RESIDENT.aggregate() != 0 {\n        return;\n    }",
        1,
    );
    assert_ne!(gauge_gated, provider, "gauge-gated census mutation anchor");
    assert_eq!(
        validate_x86_settled_tombstone_census(&gauge_gated, &idle, &allocator),
        Err(())
    );

    // Review finding B2's own mutation: the post-userspace x86 sample deleted.
    // Without it the only x86 census samples are the two that precede every live
    // reap, which is exactly the evidence gap this finding named.
    let post_userspace_dropped = x86_handlers.replacen(
        "            crate::tracing::providers::teardown::emit_tombstone_census();\n",
        "",
        1,
    );
    assert_ne!(
        post_userspace_dropped, x86_handlers,
        "post-userspace census mutation anchor"
    );
    assert_eq!(
        validate_production_tombstone_census(
            &provider,
            &procfs_trace,
            &x86_main,
            &arm_main,
            &strand_oracle,
            &post_userspace_dropped
        ),
        Err(())
    );
}

fn validate_claim_before_copy(body: &str) -> Result<(), &'static str> {
    let mask = code_mask(body);
    let claims = method_call_offsets(body, &mask, "reap_row");
    if claims.len() != 1 {
        return Err("the reap arm must contain exactly one claim");
    }
    let copies = call_offsets(body, &mask, "copy_to_user");
    if copies.is_empty() {
        return Err("the status copy disappeared");
    }
    if claims[0] > copies[0] {
        return Err("a status reaches userspace before the claim is installed");
    }
    // The reap arm also reads `claim_refused` inside its own debug log, so the
    // arm being pinned is the one that RETURNS, selected by shape rather than by
    // position: exactly one `if claim_refused` block leaves the function.
    let returning_arms: Vec<(usize, &str)> = body
        .match_indices("if claim_refused {")
        .filter_map(|(offset, _)| braced_block(body, &mask, offset).map(|arm| (offset, arm)))
        .filter(|(_, arm)| arm.contains("return"))
        .collect();
    let [(refusal, arm)] = returning_arms[..] else {
        return Err("the refused-claim arm disappeared");
    };
    if refusal > copies[0] {
        return Err("the refused-claim arm no longer precedes the copy");
    }
    if !arm.contains("ECHILD") {
        return Err("the refused-claim arm no longer returns ECHILD");
    }
    Ok(())
}

/// P6a condition C3, review finding F7. Nothing exercises `complete_wait`'s own
/// return: the join oracle calls `reap_row` directly, so the syscall-level
/// behaviour C3 specifies — the loser of the claim returns ECHILD and copies
/// nothing — was established by reading the code. This pins it in the one
/// `complete_wait` both arches dispatch to instead, so an edit that reinstates
/// copy-before-claim is red on the host.
///
/// What this does **not** prove, stated plainly: that two *concurrent* waiters
/// serialize correctly. C3's last sentence asks for a concurrent injection and
/// this PR's is sequential; that narrowing is disclosed in PLAN gate (h) and the
/// equivalence argument for it (`Process::claim_reap` is one PM-protected
/// read-modify-write, and PM is the sole serializer, so a sequential second
/// claim traverses the identical path a concurrent loser does) is unchanged by
/// this test. What the test removes is the possibility of the *ordering*
/// regressing unnoticed, which is the half that lives in the source.
#[test]
fn complete_wait_claims_before_it_copies() {
    for path in ["kernel/src/syscall/wait.rs"] {
        let source = repo_text(path);
        let body = function_body(&source, "complete_wait").to_owned();
        assert_eq!(
            validate_claim_before_copy(&body),
            Ok(()),
            "{path}: the reap arm must claim before it copies"
        );


        // Mutation 1, applied singly: a status copy placed before the claim —
        // the pre-P6a ordering C3 exists to forbid.
        let copy_first = body.replacen(
            "    let mut claim_refused = false;",
            "    let _ = copy_to_user(status_ptr, &exit_code);\n    let mut claim_refused = false;",
            1,
        );
        assert_ne!(copy_first, body, "{path}: copy-first mutation anchor");
        assert_eq!(
            validate_claim_before_copy(&copy_first),
            Err("a status reaches userspace before the claim is installed"),
            "{path}: a copy before the claim must redden this ratchet"
        );

        // Mutation 2, applied singly: the loser stops returning ECHILD and falls
        // through to report a status it did not claim.
        let refusal_dropped = body.replacen(
            "if claim_refused {\n        return SyscallResult::Err(",
            "if false {\n        return SyscallResult::Err(",
            1,
        );
        assert_ne!(refusal_dropped, body, "{path}: refusal mutation anchor");
        assert_eq!(
            validate_claim_before_copy(&refusal_dropped),
            Err("the refused-claim arm disappeared"),
            "{path}: a refused claim that still copies must redden this ratchet"
        );
    }
}

/// #646: the kernel-stack ownership oracle must measure its own workload by
/// slot identity, never by a before/after delta on the process-wide slot
/// counters. Those counters move for every kernel stack in the system, so the
/// old `slot_alloc_delta == slot_free_delta` assertion was really asserting
/// that nothing else in the system reaped a thread inside the window — a
/// quiescence property nothing enforces, red on ~25% of `-smp 4` boots.
///
/// The shapes below are census-derived, not line pins: every site that counts a
/// slot return must classify that return by identity first, and every allocator
/// entry point that counts an allocation must clear the identity state, so a
/// new allocation or return path cannot silently reopen the window.
fn validate_kstack_ownership_is_identity_scoped(
    oracle: &str,
    kernel_stack: &str,
) -> Result<(), Vec<String>> {
    let mut failures = Vec::new();
    let oracle_mask = code_mask(oracle);
    let stack_mask = code_mask(kernel_stack);

    for (label, needle) in [
        (
            "the ownership oracle stopped enrolling its stress slots in the cohort",
            "enroll_in_measurement_cohort()",
        ),
        (
            "the ownership oracle stopped asserting cohort return equality",
            "measurements.cohort_returned != measurements.cohort_enrolled",
        ),
        (
            "the ownership oracle stopped asserting one enrolment per iteration",
            "measurements.cohort_enrolled != OWNERSHIP_STRESS_ITERATIONS as u64",
        ),
        (
            "the ownership oracle stopped asserting the double-return guard",
            "measurements.cohort_double_return != 0",
        ),
        (
            "the ownership oracle stopped reconciling global and cohort returns",
            "measurements.cohort_returned + measurements.foreign_returned",
        ),
    ] {
        check(
            &mut failures,
            label,
            !code_offsets(oracle, &oracle_mask, needle).is_empty(),
        );
    }

    // The two racy assertions this repair removed must not come back.
    for (label, needle) in [
        (
            "the ownership oracle reintroduced the racy global slot equality",
            "measurements.slot_alloc_delta != measurements.slot_free_delta",
        ),
        (
            "the ownership oracle reintroduced the racy global slot balance",
            "measurements.slot_balance != 0",
        ),
    ] {
        check(
            &mut failures,
            label,
            code_offsets(oracle, &oracle_mask, needle).is_empty(),
        );
    }

    // Census: every counted slot return classifies by identity first, and the
    // classification happens before the bitmap bit is released, so the index
    // cannot be reallocated underneath it.
    let freed_sites = code_offsets(kernel_stack, &stack_mask, "KSTACK_SLOTS_FREED.fetch_add");
    let classify_sites = code_offsets(kernel_stack, &stack_mask, "cohort_note_return(self.slot())");
    check(
        &mut failures,
        &format!(
            "kernel-stack return sites ({}) and cohort classifications ({}) disagree",
            freed_sites.len(),
            classify_sites.len()
        ),
        !freed_sites.is_empty() && freed_sites.len() == classify_sites.len(),
    );
    let release_sites: Vec<usize> = ["free_stack_slot(self.allocation)"]
        .into_iter()
        .flat_map(|needle| code_offsets(kernel_stack, &stack_mask, needle))
        .collect();
    check(
        &mut failures,
        &format!(
            "kernel-stack bitmap releases ({}) and cohort classifications ({}) disagree",
            release_sites.len(),
            classify_sites.len()
        ),
        release_sites.len() == classify_sites.len(),
    );
    for (classify, freed) in classify_sites.iter().zip(freed_sites.iter()) {
        check(
            &mut failures,
            "a kernel-stack return counts the global counter before classifying it",
            classify < freed,
        );
        check(
            &mut failures,
            "a kernel-stack return releases the bitmap bit before classifying it",
            release_sites.iter().any(|release| classify < release && release < freed),
        );
    }

    // Census: every allocator entry point that counts an allocation also clears
    // the identity state, so an ordinary return of a reallocated slot is never
    // misreported as a double return of the slot's previous occupant.
    let alloc_sites = code_offsets(
        kernel_stack,
        &stack_mask,
        "KSTACK_SLOTS_ALLOCATED.fetch_add",
    );
    let clear_sites = code_offsets(kernel_stack, &stack_mask, "cohort_note_allocation(stack.slot)");
    check(
        &mut failures,
        &format!(
            "kernel-stack allocation sites ({}) and cohort clears ({}) disagree",
            alloc_sites.len(),
            clear_sites.len()
        ),
        !alloc_sites.is_empty() && alloc_sites.len() == clear_sites.len(),
    );

    failures.is_empty().then_some(()).ok_or(failures)
}

fn kstack_ownership_identity_sources() -> (String, String) {
    let teardown = repo_text("kernel/src/tracing/providers/teardown.rs");
    let oracle = function_body(&teardown, "kernel_stack_ownership_oracle_test").to_owned();
    (oracle, repo_text("kernel/src/memory/kernel_stack.rs"))
}

#[test]
fn kernel_stack_ownership_oracle_measures_by_slot_identity() {
    let (oracle, kernel_stack) = kstack_ownership_identity_sources();
    if let Err(failures) = validate_kstack_ownership_is_identity_scoped(&oracle, &kernel_stack) {
        panic!("{}", failures.join("\n"));
    }
}

#[test]
fn kstack_identity_validator_rejects_the_unsound_reads() {
    let (oracle, kernel_stack) = kstack_ownership_identity_sources();

    // Reintroducing the racy global equality must redden the ratchet.
    let racy = oracle.replace(
        "measurements.cohort_returned != measurements.cohort_enrolled",
        "measurements.slot_alloc_delta != measurements.slot_free_delta",
    );
    assert_ne!(racy, oracle, "racy-equality mutation anchor");
    assert!(validate_kstack_ownership_is_identity_scoped(&racy, &kernel_stack).is_err());

    // Deleting the enrolment must redden the ratchet.
    let unenrolled = oracle.replacen("enroll_in_measurement_cohort()", "top()", 1);
    assert_ne!(unenrolled, oracle, "enrolment mutation anchor");
    assert!(validate_kstack_ownership_is_identity_scoped(&unenrolled, &kernel_stack).is_err());

    // Deleting a return classification must redden the ratchet.
    let unclassified = kernel_stack.replacen("cohort_note_return(self.slot())", "let _ = self.slot()", 1);
    assert_ne!(unclassified, kernel_stack, "classification mutation anchor");
    assert!(validate_kstack_ownership_is_identity_scoped(&oracle, &unclassified).is_err());

    // Deleting an allocator-side clear must redden the ratchet.
    let uncleared = kernel_stack.replacen("cohort_note_allocation(stack.slot)", "let _ = stack.slot", 1);
    assert_ne!(uncleared, kernel_stack, "clear mutation anchor");
    assert!(validate_kstack_ownership_is_identity_scoped(&oracle, &uncleared).is_err());
}

/// Marker variables the x86 production-profile gate declares for itself.
///
/// A census rather than a pinned list: the shape is "every marker constant this
/// script declares is spent on an assertion", so adding a constant without
/// asserting it, or deleting the assertion that spends one, is what reddens the
/// ratchet. A literal list of today's marker names would go stale the first time
/// the shipped profile grew a milestone, and would say nothing about whether the
/// listed markers were actually consumed.
/// A declared marker is "spent" either directly - an inline
/// `test "$(marker_count "$NAME")" -eq N` - or indirectly: captured into a
/// variable (`VAR=$(marker_count "$NAME")`) that is itself later pinned with
/// an exact-count assertion (`test "$VAR" -eq N`). #673 review, B2: the
/// liveness check needs the SAME marker sampled twice (before/after a
/// stimulus), which only the indirect form can express - it is a strictly
/// stronger spend than the direct form's single presence pin, not a weaker
/// one, so it counts as spent here.
fn x86_prod_marker_is_spent(script: &str, name: &str) -> bool {
    let direct = format!("test \"$(marker_count \"${name}\")\" -eq ");
    if script.contains(&direct) {
        return true;
    }
    let assign_suffix = format!("=$(marker_count \"${name}\")");
    script.lines().any(|line| {
        let Some(var) = line.trim_start().strip_suffix(assign_suffix.as_str()) else {
            return false;
        };
        let var = var.trim();
        if var.is_empty()
            || !var
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        {
            return false;
        }
        script.contains(&format!("test \"${var}\" -eq "))
    })
}

fn x86_prod_declared_markers(script: &str) -> Vec<&str> {
    script
        .lines()
        .filter_map(|line| {
            let (name, value) = line.split_once('=')?;
            if !name.ends_with("_LITERAL") && !name.ends_with("_PREFIX") {
                return None;
            }
            if !name
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            {
                return None;
            }
            value.starts_with('\'').then_some(name)
        })
        .collect()
}

/// Marker arrays the same script declares, by the same census rule.
fn x86_prod_declared_marker_arrays(script: &str) -> Vec<&str> {
    script
        .lines()
        .filter_map(|line| {
            let (name, value) = line.split_once('=')?;
            if !name.ends_with("_MARKERS") {
                return None;
            }
            if !name
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            {
                return None;
            }
            (value == "(").then_some(name)
        })
        .collect()
}

/// The #540 x86 production-profile gate's *verdict mechanism*, not its marker
/// vocabulary.
///
/// This gate is the only x86 boot that ever executes the shipped zero-feature
/// kernel, so a silent abort inside it is worse than in the boot-test harness:
/// there is no second x86 gate that would catch the same regression. The checks
/// below therefore pin the machinery that makes a red loud and unfakeable --
/// `set -e` with errtrace and the ERR trap installed, the poll verdict spent on
/// an explicit `test` rather than a bare boolean, no `set +` re-enabling, no
/// `exit` able to pre-empt the verdict, and serial preserved on the way out --
/// plus the two properties specific to this gate: that its build carries no
/// `--features` flag (the omission is the whole gate), and that every marker
/// constant and marker array it declares is spent on an exact-count assertion.
///
/// Exact counts only: an `-eq` assertion can go red, a `-ge 0` cannot, and a
/// gate whose assertions cannot go red is the failure mode this ratchet exists
/// to prevent.
fn validate_x86_prod_profile_harness(script: &str) -> Result<(), ()> {
    const TRAP: &str = "trap 'report_gate_failure \"$LINENO\" \"$BASH_COMMAND\"' ERR";
    const VERDICT: &str = "test \"$reached\" = true";
    // #673 review, B4.3/B4.4: the build line now carries a bash-3.2-safe
    // feature-array expansion (docker/qemu m3) so this constant tracks the
    // real line, and the per-line --features scan below (not this literal)
    // is what actually forbids a hardcoded --features flag.
    const BUILD: &str = "cargo build --release ${FEATURE_ARGS[@]+\"${FEATURE_ARGS[@]}\"} --bin qemu-uefi";

    // Verdict machinery.
    if !script.contains("set -euo pipefail")
        || !script.contains("\nset -E")
        || !script.contains(TRAP)
        || script.contains("set +")
        || !script.contains(VERDICT)
    {
        return Err(());
    }

    // The verdict must be recorded false, raised true, and only then spent.
    let verdict_false = script.find("reached=false").ok_or(())?;
    let verdict_true = script.find("reached=true").ok_or(())?;
    let verdict_spent = script.find(VERDICT).ok_or(())?;
    if script.matches("reached=false").count() != 1
        || script.matches("reached=true").count() != 1
        || script.matches("$reached").count() != 1
        || verdict_false >= verdict_true
        || verdict_true >= verdict_spent
    {
        return Err(());
    }

    // No exit may pre-empt the verdict. The trap's re-raise is the only one this
    // gate needs, and it runs after a verdict has already been found false.
    for line in script.lines() {
        let statement = line.trim();
        if statement.split_whitespace().next() == Some("exit")
            && statement != "exit \"$exit_code\""
        {
            eprintln!("x86 production-profile gate gained a pre-empting exit: {statement}");
            return Err(());
        }
    }

    // #673 review, mi6: the anti-vacuity knob's own constraint (only empty
    // or exactly "disable_x86_prod_init") must stay enforced structurally,
    // not only at runtime -- deleting this one line would silently restore
    // the unconstrained knob B5 was filed about.
    const KNOB_CONSTRAINT: &str = "test -z \"$X86_PROD_PROFILE_EXTRA_FEATURES\" -o \"$X86_PROD_PROFILE_EXTRA_FEATURES\" = \"disable_x86_prod_init\"";
    if !script.contains(KNOB_CONSTRAINT) {
        return Err(());
    }

    // The build must stay feature-free: a --features flag anywhere on a cargo
    // line would silently turn this into a second boot-test gate.
    if !script.contains(BUILD) {
        return Err(());
    }
    for line in script.lines() {
        let statement = line.trim();
        if (statement.starts_with("cargo ") || statement.contains(" cargo "))
            && statement.contains("--features")
        {
            eprintln!("x86 production-profile gate gained a --features build: {statement}");
            return Err(());
        }
    }

    // Census: every declared marker constant is spent on an exact-count assertion,
    // directly or indirectly (#673 review, B2: a before/after liveness delta
    // captures a marker_count() into a variable so it can be pinned twice).
    let markers = x86_prod_declared_markers(script);
    if markers.is_empty() {
        return Err(());
    }
    for name in &markers {
        if !x86_prod_marker_is_spent(script, name) {
            eprintln!("x86 production-profile gate declares {name} but never asserts it");
            return Err(());
        }
    }

    // Census: every declared marker array is spent on a zero-count loop, and
    // carries at least one marker.
    let arrays = x86_prod_declared_marker_arrays(script);
    if arrays.is_empty() {
        return Err(());
    }
    for name in &arrays {
        // The script loops over each array twice -- once to report observed values
        // and once to assert them -- so the spending loop is *an* occurrence, not
        // the first one.
        let loop_head = format!("for marker in \"${{{name}[@]}}\"; do");
        let consumed = script.match_indices(&loop_head).any(|(start, _)| {
            let tail = &script[start..];
            let end = tail.find("\ndone").unwrap_or(tail.len());
            tail[..end].contains("test \"$(marker_count \"$marker\")\" -eq 0")
        });
        let declaration = script.find(&format!("\n{name}=(")).ok_or(())?;
        let body_end = script[declaration..].find("\n)").ok_or(())? + declaration;
        let entries = script[declaration..body_end]
            .lines()
            .filter(|line| line.trim().starts_with('\''))
            .count();
        if !consumed || entries == 0 {
            eprintln!("x86 production-profile gate array {name} is unconsumed or empty");
            return Err(());
        }
    }

    // Each marker assertion is an exact count. A relaxed comparison here is how
    // a gate stops being able to fail. Two shapes are exact: a literal 0 or 1,
    // and an equality against an expectation this script derives from its own
    // bytes (`VAR=$(grep -c... "${BASH_SOURCE[0]}")`, the census-not-a-list
    // shape of #549/#551/[[gate-target-fidelity-528]]). Anything else -- any
    // non-`-eq` comparison, and any `-eq "$VAR"` whose VAR is not traceable to
    // such a self-census -- is still a relaxation and still reddens here.
    for line in script.lines() {
        let statement = line.trim();
        if statement.contains("marker_count") && statement.starts_with("test ") {
            let exact_literal = statement.ends_with("-eq 0") || statement.ends_with("-eq 1");
            let exact_self_derived = x86_prod_eq_rhs_variable(statement)
                .map(|var| x86_prod_expectation_is_self_derived(script, var))
                .unwrap_or(false);
            if !(exact_literal || exact_self_derived) {
                eprintln!("x86 production-profile gate relaxed a marker assertion: {statement}");
                return Err(());
            }
        }
    }

    // The three assertions that are not marker counts, and the failure-path
    // serial preservation that makes a red diagnosable at all.
    if !script.contains("test \"$(crash_count)\" -eq 0")
        || !script.contains("test \"$PROMPT_AFTER\" -gt \"$PROMPT_BEFORE\"")
        || !script.contains("cp \"$OUTPUT_DIR\"/serial_*.txt \"$failure_dir/\"")
    {
        return Err(());
    }

    Ok(())
}

/// The variable name on the right of a `... -eq "$NAME"` comparison, if the
/// statement ends in exactly that shape. `None` for a literal right-hand side,
/// for any comparison that is not `-eq`, and for anything else.
/// claim-lint:ok: mechanical description of the parser defined immediately
/// below; its holes are closed by the two mutation legs named "marker
/// assertion pinned to an underived variable" and "self-census derivation
/// hand-pinned" in x86_production_profile_gate_ratchet_is_not_vacuous, in
/// tests/teardown_structure.rs.
fn x86_prod_eq_rhs_variable(statement: &str) -> Option<&str> {
    let rhs = statement.rsplit_once(" -eq ")?.1.trim();
    let name = rhs.strip_prefix("\"$")?.strip_suffix('"')?;
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return None;
    }
    Some(name)
}

/// Whether `var` is an expectation the script derives from its own bytes: it is
/// either assigned directly from a `grep -c` over `"${BASH_SOURCE[0]}"`, or
/// every assignment to it is a bare integer, `$((VAR OP N))` arithmetic
/// whose VAR is itself self-derived and whose N is a bare integer literal
/// (round 3, N1 review fix: the additive implicit-default-NIC count), or
/// another such variable. A name with no assignment at all, or with any
/// assignment from anything else (a caller-supplied environment value, a
/// serial-log read, a hand-pinned string, or arithmetic over a non-derived
/// variable), is not self-derived and does not license an inexact-looking
/// assertion.
/// claim-lint:ok: mechanical description of the predicate defined
/// immediately below; the mutation legs "self-census derivation
/// hand-pinned" and "arithmetic derivation hand-pinned" in
/// x86_production_profile_gate_ratchet_is_not_vacuous, in
/// tests/teardown_structure.rs, redden when the derivation it looks for
/// becomes a hand-pinned constant.
fn x86_prod_expectation_is_self_derived(script: &str, var: &str) -> bool {
    x86_prod_expectation_is_self_derived_depth(script, var, 0)
}

fn x86_prod_expectation_is_self_derived_depth(script: &str, var: &str, depth: usize) -> bool {
    if depth > 4 {
        return false;
    }
    let prefix = format!("{var}=");
    let mut saw_assignment = false;
    let mut all_ok = true;
    for line in script.lines() {
        let statement = line.trim();
        let Some(rhs) = statement.strip_prefix(prefix.as_str()) else {
            continue;
        };
        saw_assignment = true;
        let rhs = rhs.trim();
        if rhs.starts_with("$(grep -c") && rhs.contains("\"${BASH_SOURCE[0]}\"") {
            continue;
        }
        let bare = rhs
            .split_once(" || ")
            .map(|(head, _)| head)
            .unwrap_or(rhs)
            .trim()
            .trim_matches('"');
        if !bare.is_empty() && bare.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Some(inner) = bare.strip_prefix("$((").and_then(|s| s.strip_suffix("))")) {
            let inner = inner.trim();
            let mut parts = inner.splitn(2, |c| c == '+' || c == '-');
            if let (Some(lhs), Some(offset)) = (parts.next(), parts.next()) {
                let lhs = lhs.trim();
                let offset = offset.trim();
                let lhs_is_name = !lhs.is_empty() && lhs.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
                let offset_is_literal = !offset.is_empty() && offset.bytes().all(|b| b.is_ascii_digit());
                if lhs_is_name && offset_is_literal && x86_prod_expectation_is_self_derived_depth(script, lhs, depth + 1) {
                    continue;
                }
            }
        }
        if let Some(other) = bare.strip_prefix('$') {
            let other = other.trim_matches(|c| c == '{' || c == '}');
            if other != var && x86_prod_expectation_is_self_derived_depth(script, other, depth + 1) {
                continue;
            }
        }
        all_ok = false;
    }
    saw_assignment && all_ok
}

#[test]
fn x86_production_profile_gate_verdict_discipline_holds() {
    let gate = repo_text("docker/qemu/run-x86-prod-profile-boot-test.sh");
    assert!(
        validate_x86_prod_profile_harness(&gate).is_ok(),
        "x86 production-profile gate lost its verdict discipline or a marker assertion"
    );
}


/// Each element line of the shell array `name` in `script`, removed. The
/// mutation this feeds must EMPTY the array; deriving the element lines from
/// the script keeps it applying when the array grows, where a hardcoded list of
/// element texts silently stops emptying it (R157, after #796 added a 20th
/// marker the old list did not name).
/// claim-lint:ok: R157 finding, recorded in
/// planning/green-program/syscalls/796-FCNTL-EAGAIN-2026-09-05.md; the
/// caller's `report_vacuity` asserts both that the mutation applies and that it
/// reddens, so a mutation that stops applying fails this suite.
fn empty_shell_array(script: &str, name: &str) -> String {
    let mut opener = String::from(name);
    opener.push_str("=");
    opener.push('(');
    let mut out = Vec::new();
    let mut inside = false;
    for line in script.lines() {
        if !inside && line.trim_start().starts_with(&opener) {
            inside = true;
            out.push(line);
            continue;
        }
        if inside {
            if line.trim() == ")" {
                inside = false;
                out.push(line);
            }
            continue;
        }
        out.push(line);
    }
    assert!(
        !inside,
        "shell array {} in the gate script is never closed",
        name
    );
    let mut joined = out.join("\n");
    if script.ends_with('\n') {
        joined.push('\n');
    }
    joined
}

#[test]
fn x86_production_profile_gate_ratchet_is_not_vacuous() {
    let gate = repo_text("docker/qemu/run-x86-prod-profile-boot-test.sh");

    let report_vacuity = |label: &str, mutated: String| {
        assert_ne!(mutated, gate, "{label} mutation must apply");
        assert!(
            validate_x86_prod_profile_harness(&mutated).is_err(),
            "{label} must redden the x86 production-profile ratchet"
        );
    };

    // Losing errtrace makes the ERR trap invisible inside functions, which is the
    // exact shape that produced silent x86 reds before #668.
    report_vacuity("errtrace removed", gate.replacen("\nset -E", "\nset -e", 1));
    // Losing the trap itself returns the gate to dying with no verdict text.
    report_vacuity(
        "ERR trap removed",
        gate.replacen(
            "trap 'report_gate_failure \"$LINENO\" \"$BASH_COMMAND\"' ERR",
            "",
            1,
        ),
    );
    // A bare boolean is silent under set -e.
    report_vacuity(
        "bare-boolean verdict",
        gate.replacen("test \"$reached\" = true", "$reached", 1),
    );
    // Re-enabling errexit off would let assertions pass through unread.
    report_vacuity(
        "errexit disabled",
        gate.replacen("set -euo pipefail", "set -euo pipefail\nset +e", 1),
    );
    // An early exit before the verdict is spent.
    report_vacuity(
        "verdict pre-empted by an exit",
        gate.replacen(
            "test \"$reached\" = true",
            "exit 0\ntest \"$reached\" = true",
            1,
        ),
    );
    // The whole point of the gate is the featureless build.
    report_vacuity(
        "featured build",
        gate.replacen(
            "cargo build --release ${FEATURE_ARGS[@]+\"${FEATURE_ARGS[@]}\"} --bin qemu-uefi",
            "cargo build --release --features boot_tests ${FEATURE_ARGS[@]+\"${FEATURE_ARGS[@]}\"} --bin qemu-uefi",
            1,
        ),
    );
    // B5's knob constraint deleted would silently restore the unconstrained
    // knob (#673 review, mi6).
    report_vacuity(
        "knob constraint deleted",
        gate.replacen(
            "test -z \"$X86_PROD_PROFILE_EXTRA_FEATURES\" -o \"$X86_PROD_PROFILE_EXTRA_FEATURES\" = \"disable_x86_prod_init\"\n",
            "",
            1,
        ),
    );
    // A marker constant declared but never spent.
    report_vacuity(
        "unspent marker constant",
        gate.replacen(
            "CONSOLE_PROMPT_LITERAL='breenix> '",
            "CONSOLE_PROMPT_LITERAL='breenix> '\nUNSPENT_LITERAL='never asserted'",
            1,
        ),
    );
    // A marker assertion deleted.
    report_vacuity(
        "census assertion deleted",
        gate.replacen(
            "test \"$(marker_count \"$TOMBSTONE_CENSUS_PROD_LITERAL\")\" -eq 1",
            "",
            1,
        ),
    );
    // A marker assertion relaxed until it cannot fail.
    report_vacuity(
        "census assertion relaxed",
        gate.replacen(
            "test \"$(marker_count \"$TOMBSTONE_CENSUS_PROD_LITERAL\")\" -eq 1",
            "test \"$(marker_count \"$TOMBSTONE_CENSUS_PROD_LITERAL\")\" -ge 0",
            1,
        ),
    );
    // The self-derived arm is not a hole: an `-eq "$VAR"` whose VAR the script
    // does not derive from its own bytes is still a relaxation.
    report_vacuity(
        "marker assertion pinned to an underived variable",
        gate.replacen(
            "test \"$(marker_count \"$TOMBSTONE_CENSUS_PROD_LITERAL\")\" -eq 1",
            "test \"$(marker_count \"$TOMBSTONE_CENSUS_PROD_LITERAL\")\" -eq \"$UNDERIVED_EXPECTATION\"",
            1,
        ),
    );
    // And the self-census that licenses the derived arm cannot be quietly
    // replaced by a hand-pinned constant.
    report_vacuity(
        "self-census derivation hand-pinned",
        gate.replacen(
            "EXPECTED_VIRTIO_BLK=$(grep -cE -- '^[[:space:]]*-device virtio-blk-pci,drive=' \"${BASH_SOURCE[0]}\") || true",
            "EXPECTED_VIRTIO_BLK=\"$SOME_OTHER_VALUE\"",
            1,
        ),
    );
    // The additive-arithmetic arm (round 3, N1 review fix) cannot smuggle
    // in an underived variable either: the left-hand operand of the
    // `$((VAR + N))` shape must itself be self-derived, not merely present.
    report_vacuity(
        "arithmetic derivation hand-pinned",
        gate.replacen(
            "EXPECTED_E1000=$((EXPECTED_E1000_FLAGS + 1))",
            "EXPECTED_E1000=$((SOME_OTHER_VALUE + 1))",
            1,
        ),
    );
    // The profile-fidelity negative control emptied. Derived from the array in
    // the script rather than from a literal list of its elements: R157 caught
    // this mutation silently failing to apply after #796 added a 20th marker,
    // which left the ratchet reporting a vacuity it had not actually driven. The
    // campaign's standing rule -- census shapes, not name lists -- applies to
    // the mutation as much as to the assertion.
    // claim-lint:ok: #549, #551 and #527-r1 are the 3 prior instances of that
    // rule; the R157 measurement is in the #796 doc's branch-defect section.
    report_vacuity(
        "profile-fidelity array emptied",
        empty_shell_array(&gate, "TEST_ONLY_MARKERS"),
    );
    // The zero-count loop that spends the negative control removed.
    report_vacuity(
        "profile-fidelity loop unwired",
        gate.replacen(
            "for marker in \"${TEST_ONLY_MARKERS[@]}\"; do\n    test \"$(marker_count \"$marker\")\" -eq 0\ndone",
            "",
            1,
        ),
    );
    // Crash and liveness assertions removed.
    report_vacuity(
        "crash assertion deleted",
        gate.replacen("test \"$(crash_count)\" -eq 0", "", 1),
    );
    report_vacuity(
        "liveness assertion deleted",
        gate.replacen("test \"$PROMPT_AFTER\" -gt \"$PROMPT_BEFORE\"", "", 1),
    );
    // Serial preservation removed: a red with no serial is not diagnosable.
    report_vacuity(
        "serial preservation deleted",
        gate.replacen("cp \"$OUTPUT_DIR\"/serial_*.txt \"$failure_dir/\"", "", 1),
    );
}

/// #884: the console-prompt liveness check's own verdict SHAPE, not the
/// generic verdict machinery `validate_x86_prod_profile_harness` already
/// covers above. A bare `test "$PROMPT_BEFORE" -eq 1` already routes a
/// failure through `report_gate_failure` via this script's `set -e` +
/// `set -E` + ERR trap -- proven structurally by
/// `x86_production_profile_gate_verdict_discipline_holds` and
/// `gate_scripts_with_verdict_trap_have_no_preempting_exits` (both this
/// file), and directly by the shell-level proof in
/// planning/green-program/gates/X86-PROD-GATE-884-ROUND-2026-09-06.md.
/// What a bare `test` does NOT do is say which liveness fact failed, or
/// correct the GATE_BOOT_FACTS line already written before this liveness
/// window even starts, whose `ended_by` field otherwise stays stuck at
/// whatever the earlier steady-state poll loop recorded (typically
/// scored_pass) on a boot that goes on to fail here -- #884 own "no ...
/// ended_by marker" report. This checks that the three prompt-liveness
/// assertions are wrapped in a check-and-false block that names a distinct
/// `ended_by` cause (at minimum `prompt_absent`, the #884 report own
/// PROMPT_BEFORE=0 shape), re-emits GATE_BOOT_FACTS with it, prints the
/// pre-adjudicated host-contention read (#826), and reaches the ERR trap
/// through a bare `false` as its own last statement, never `exit`.
/// claim-lint:ok: #884, proven by the mutation legs in
/// x86_production_profile_gate_prompt_liveness_ratchet_is_not_vacuous
/// below -- reverting to a bare `test` or swapping the terminal `false`
/// for `exit` reddens that test.
fn x86_prod_prompt_liveness_failure_names_its_cause(script: &str) -> bool {
    const GUARD: &str = "if ! test \"$PROMPT_AFTER\" -gt \"$PROMPT_BEFORE\" || ! test \"$PROMPT_BEFORE\" -eq 1 || ! test \"$PROMPT_AFTER\" -eq 2; then";
    let Some(start) = script.find(GUARD) else {
        return false;
    };
    let tail = &script[start..];
    let Some(end) = tail.find("\nfi\n") else {
        return false;
    };
    let block = &tail[..end];
    block.contains("PROMPT_LIVENESS_ENDED_BY=\"prompt_absent\"")
        && block.contains("gbf_emit_line 1 ")
        && block.contains("$PROMPT_LIVENESS_ENDED_BY")
        && block.contains("gate_boot_facts.txt")
        && block.contains("#826")
        && block
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .last()
            == Some("false")
}

#[test]
fn x86_production_profile_gate_prompt_liveness_failure_routes_through_verdict() {
    let gate = repo_text("docker/qemu/run-x86-prod-profile-boot-test.sh");
    assert!(
        x86_prod_prompt_liveness_failure_names_its_cause(&gate),
        "the x86 production-profile gate console-prompt liveness check must \
         name a distinct ended_by cause, re-emit GATE_BOOT_FACTS, print the \
         #826 host-contention read, and reach the ERR trap via a bare `false`"
    );
}

#[test]
fn x86_production_profile_gate_prompt_liveness_ratchet_is_not_vacuous() {
    let gate = repo_text("docker/qemu/run-x86-prod-profile-boot-test.sh");
    assert!(
        x86_prod_prompt_liveness_failure_names_its_cause(&gate),
        "must be clean before mutation"
    );

    const GUARD: &str = "if ! test \"$PROMPT_AFTER\" -gt \"$PROMPT_BEFORE\" || ! test \"$PROMPT_BEFORE\" -eq 1 || ! test \"$PROMPT_AFTER\" -eq 2; then";
    let start = gate.find(GUARD).expect("guard present before mutation");
    let tail = &gate[start..];
    let block_end =
        start + tail.find("\nfi\n").expect("block closes before mutation") + "\nfi\n".len();

    // #884 own pre-fix shape: three bare `test` assertions, no named
    // cause, no GATE_BOOT_FACTS correction, no host-contention read -- the
    // exact shape this file's `validate_x86_prod_profile_harness` already
    // accepted, which is precisely why #884 needed a second, narrower
    // ratchet rather than a stricter version of the first one.
    let bare_shape = "test \"$PROMPT_AFTER\" -gt \"$PROMPT_BEFORE\"\ntest \"$PROMPT_BEFORE\" -eq 1\ntest \"$PROMPT_AFTER\" -eq 2\n";
    let mut reverted = gate.clone();
    reverted.replace_range(start..block_end, bare_shape);
    assert_ne!(reverted, gate, "reverting to the bare shape must apply");
    assert!(
        !x86_prod_prompt_liveness_failure_names_its_cause(&reverted),
        "reverting to #884 bare three-assertion shape must redden this ratchet"
    );
    // The reverted shape is a readability/diagnosability regression, not a
    // verdict-machinery one -- it still satisfies the generic verdict
    // rules (a bare `test` is not a pre-empting `exit`), which is exactly
    // why THIS ratchet, not that one, is what must catch it.
    assert!(
        validate_x86_prod_profile_harness(&reverted).is_ok(),
        "the bare shape must still satisfy the generic verdict machinery"
    );

    // Dropping only the named cause (leaving the rest of the block, and its
    // terminal `false`, intact) must also redden.
    let no_cause = gate.replacen(
        "PROMPT_LIVENESS_ENDED_BY=\"prompt_absent\"",
        "PROMPT_LIVENESS_ENDED_BY=\"unknown\"",
        1,
    );
    assert_ne!(no_cause, gate, "ended_by mutation must apply");
    assert!(
        !x86_prod_prompt_liveness_failure_names_its_cause(&no_cause),
        "losing the named prompt_absent cause must redden this ratchet"
    );

    // Swapping the terminal `false` for `exit 1` must redden both this
    // ratchet and the generic pre-empting-exit census -- the two ratchets
    // agreeing is what proves this shape is still routed through the same
    // trap the rest of the script uses, not a parallel exit path.
    let false_rel = tail
        .rfind("\n    false\nfi\n")
        .expect("terminal false present");
    let false_abs = start + false_rel;
    let mut exit_mutated = gate.clone();
    exit_mutated.replace_range(
        false_abs..false_abs + "\n    false\nfi\n".len(),
        "\n    exit 1\nfi\n",
    );
    assert_ne!(exit_mutated, gate, "exit mutation must apply");
    assert!(
        !x86_prod_prompt_liveness_failure_names_its_cause(&exit_mutated),
        "swapping the terminal false for exit must redden this ratchet"
    );
    assert!(
        verdict_trap_has_no_preempting_exit(&exit_mutated).is_err(),
        "swapping the terminal false for exit must also redden the generic \
         pre-empting-exit census"
    );
}

/// GATE VERDICT DISCIPLINE, WIDENED (#802/#805) -- each gate script that
/// carries the `report_gate_failure`-via-ERR-trap architecture, not just
/// `run-x86-prod-profile-boot-test.sh`.
///
/// #802 found that script's own preflight checks reaching a bare `exit 1`
/// before its ERR trap existed, silently losing the gate's verdict line; #805
/// fixed it by routing the rejection through the trap instead (`echo`
/// diagnostic + bare `false`, so `set -e` fires the trap and
/// `report_gate_failure` prints the FAIL line before re-raising). That fix
/// disclosed its own scope: six sibling gate scripts carry the identical
/// `report_gate_failure`/ERR-trap architecture and were left with the
/// pre-#805 shape, because whether each one's own preflights should route
/// through its own trap was "a judgement about that gate's verdict model,
/// not a red [that PR's] branch is carrying." This is that judgement, made
/// uniformly: each script with the shape gets the #805 idiom, and the rule
/// below is the ratchet that keeps it that way.
///
/// The set of scripts this applies to is a CENSUS, not a file list (per
/// [[gate-target-fidelity-528]]-style precedent: pinning a name list is the
/// mistake this campaign has made three times already, #549/#551/#527-r1).
/// `has_report_gate_failure_verdict_trap` below reads each script's own text
/// for the defining shape -- a `report_gate_failure() {` function AND a
/// `trap ... ERR` line that arms it -- so a future gate script that adopts
/// this idiom is covered automatically, and the anti-vacuity test just below
/// checks that the census has not silently gone empty.
fn shell_scripts_below(relative: &str) -> Vec<(String, String)> {
    fn visit(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
        for entry in fs::read_dir(dir).expect("read script directory") {
            let path = entry.expect("read directory entry").path();
            if path.is_dir() {
                visit(root, &path, out);
            } else if path.extension().is_some_and(|extension| extension == "sh") {
                let relative = path
                    .strip_prefix(root)
                    .expect("script below repository root")
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((
                    relative,
                    fs::read_to_string(&path).expect("read shell script"),
                ));
            }
        }
    }

    let root = repo_root();
    let mut scripts = Vec::new();
    visit(&root, &root.join(relative), &mut scripts);
    scripts.sort_by(|left, right| left.0.cmp(&right.0));
    scripts
}

/// Each `.sh` script under `docker/qemu/` and `scripts/`, sorted by path --
/// the two directories the widened ratchet's own census scope names.
fn gate_and_utility_shell_scripts() -> Vec<(String, String)> {
    let mut all = shell_scripts_below("docker/qemu");
    all.extend(shell_scripts_below("scripts"));
    all.sort_by(|left, right| left.0.cmp(&right.0));
    all
}

/// Whether `script` carries the `report_gate_failure`-via-ERR-trap verdict
/// architecture: a function definition by that exact name, AND a `trap`
/// line that arms it on `ERR`. Both are required -- a function that is
/// not armed, or a trap that arms something else, is not this shape.
fn has_report_gate_failure_verdict_trap(script: &str) -> bool {
    let has_function = script.contains("report_gate_failure() {");
    let has_trap = script.lines().any(|line| {
        let statement = line.trim();
        statement.starts_with("trap")
            && statement.contains("report_gate_failure")
            && statement.contains("ERR")
    });
    has_function && has_trap
}

/// The local variable `report_gate_failure` captures `$?` into, as its
/// first statement (`local <name>=$?`). Each script in the census opens
/// its handler this way (6 as `exit_code`, `run-coreproof-gate.sh` as
/// `status`) -- the widened no-pre-empting-exit rule's one admitted `exit`
/// is this function's own re-raise of that variable, whatever it is named
/// in a given script.
fn report_gate_failure_status_variable(script: &str) -> Option<&str> {
    let body_start = script.find("report_gate_failure() {")?;
    let after_brace = &script[body_start + "report_gate_failure() {".len()..];
    for line in after_brace.lines() {
        let statement = line.trim();
        if statement.is_empty() {
            continue;
        }
        let rest = statement.strip_prefix("local ")?;
        let (name, value) = rest.split_once('=')?;
        return (value == "$?").then(|| name.trim());
    }
    None
}

/// Splits a trimmed, non-comment shell line into individual statements on
/// `;`, `&&`, and `||`, tracking single- and double-quote state (toggled
/// per-line, not carried across lines) so a separator character INSIDE a
/// quoted string is not treated as a statement boundary. This is what lets
/// `verdict_trap_has_no_preempting_exit` see a case-arm's
/// `*) echo "..."; exit 1 ;;` or an `||`-guarded group's
/// `cmd || { echo "..."; exit 1; }` the same way it already saw a
/// standalone `exit 1` line -- both forms appeared among the exits this
/// campaign's #802/#805/widened-ratchet repairs removed (review finding F2
/// on the widened-ratchet doc: the single-token-per-line scan the doc
/// itself disclosed as a blind spot silently passed both reverted shapes).
/// The quote tracking is what keeps this from false-positiving on
/// `run-coreproof-gate.sh`'s `awk -F= ... '$1 == required { print $2; exit }'`
/// line, where the `;` and the `exit` both sit inside a single-quoted AWK
/// script, not bash control flow -- caught live when this rule first
/// shipped without quote awareness. Still not a full shell parser: quote
/// state resets at the start of each physical line rather than following a
/// `\`-continued logical line across a line break, and it does not handle
/// backslash-escaped quotes -- neither shape appears in the sites this
/// rule polices today.
fn split_shell_statements(line: &str) -> Vec<&str> {
    let mut segments = Vec::new();
    let mut start = 0;
    let mut in_single = false;
    let mut in_double = false;
    for (i, c) in line.char_indices() {
        match c {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            ';' | '&' | '|' if !in_single && !in_double => {
                segments.push(&line[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    segments.push(&line[start..]);
    segments
}

/// The widened #802/#805 no-pre-empting-exit rule, generalized from
/// `validate_x86_prod_profile_harness`'s own scan: no *statement* in a
/// verdict-trap script may open with the token `exit` except the exact
/// re-raise of `report_gate_failure`'s own captured status variable. A
/// script whose handler does not open with the expected `local <var>=$?`
/// shape is itself a violation (the census cannot derive a re-raise to
/// exempt) rather than a silent pass. Each line is split into its
/// constituent statements (`split_shell_statements` above) before the
/// leading-token check, so an `exit` embedded after a case label or inside
/// an `||`-guarded group is caught the same way a standalone `exit` line
/// is -- not just the first token of the raw line.
fn verdict_trap_has_no_preempting_exit(script: &str) -> Result<(), String> {
    let status_var = report_gate_failure_status_variable(script).ok_or_else(|| {
        "report_gate_failure does not open with `local <var>=$?`".to_string()
    })?;
    let reraise = format!("exit \"${status_var}\"");
    for line in script.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        for statement in split_shell_statements(trimmed) {
            let statement = statement.trim();
            if statement.split_whitespace().next() == Some("exit") && statement != reraise {
                return Err(format!("pre-empting exit: {statement}"));
            }
        }
    }
    Ok(())
}

#[test]
fn gate_scripts_with_verdict_trap_have_no_preempting_exits() {
    let covered: Vec<(String, String)> = gate_and_utility_shell_scripts()
        .into_iter()
        .filter(|(_, text)| has_report_gate_failure_verdict_trap(text))
        .collect();

    // Anti-vacuity floor: a lower bound on a census measured at exactly
    // seven scripts when this ratchet was widened (#805's five siblings --
    // run-x86-boot-tests.sh, run-x86-tty-oracle-gate.sh,
    // run-aarch64-tty-oracle-gate.sh, run-fs-fault-gate.sh,
    // run-ext2-lock-race-gate.sh, run-coreproof-gate.sh -- plus
    // run-x86-prod-profile-boot-test.sh itself), not a closed name list: the
    // census is free to grow.
    assert!(
        covered.len() >= 7,
        "the report_gate_failure/ERR-trap census found only {} script(s); expected at least 7",
        covered.len()
    );

    let mut failures = Vec::new();
    for (path, text) in &covered {
        if let Err(reason) = verdict_trap_has_no_preempting_exit(text) {
            failures.push(format!("{path}: {reason}"));
        }
    }
    assert!(
        failures.is_empty(),
        "verdict-trap gate script(s) carry a pre-empting exit:\n{}",
        failures.join("\n")
    );
}

#[test]
fn verdict_trap_no_preempting_exit_rule_is_not_vacuous() {
    // The census itself finds the trap shape.
    let gate = repo_text("docker/qemu/run-x86-tty-oracle-gate.sh");
    assert!(
        has_report_gate_failure_verdict_trap(&gate),
        "run-x86-tty-oracle-gate.sh must be found by the verdict-trap census"
    );
    assert!(
        verdict_trap_has_no_preempting_exit(&gate).is_ok(),
        "run-x86-tty-oracle-gate.sh must be clean before mutation"
    );

    // Planting a bare preflight `exit 1` on one of the six newly-covered
    // siblings (#802's own shape, reproduced deliberately) must redden the
    // rule by name.
    let mutated = gate.replacen(
        "BREENIX_GATE_TMP=\"${BREENIX_GATE_TMP:-/tmp}\"\nOUTPUT_ROOT=\"$BREENIX_GATE_TMP/breenix_x86_tty_oracle\"",
        "BREENIX_GATE_TMP=\"${BREENIX_GATE_TMP:-/tmp}\"\nif [ -z \"$BREENIX_GATE_TMP\" ]; then\n    exit 1\nfi\nOUTPUT_ROOT=\"$BREENIX_GATE_TMP/breenix_x86_tty_oracle\"",
        1,
    );
    assert_ne!(mutated, gate, "mutation must apply");
    let result = verdict_trap_has_no_preempting_exit(&mutated);
    assert!(
        result.is_err(),
        "a planted bare exit must redden the widened no-pre-empting-exit rule"
    );
    assert!(
        result.unwrap_err().contains("exit 1"),
        "the reddened reason should name the planted exit"
    );

    // And the predicate that derives the re-raise variable is itself not
    // hand-waved: a handler that does not open with `local <var>=$?` must
    // be treated as a violation, not silently accepted.
    let no_local = gate.replacen("    local exit_code=$?\n", "", 1);
    assert_ne!(no_local, gate, "mutation must apply");
    assert!(
        verdict_trap_has_no_preempting_exit(&no_local).is_err(),
        "a handler missing its `local <var>=$?` opener must redden, not pass"
    );
}

#[test]
fn verdict_trap_no_preempting_exit_rule_catches_inline_exit_shapes() {
    // Review finding F2 on the widened-ratchet doc, reproduced directly:
    // reverting either of these two real repaired sites back to their
    // pre-repair `exit 1` shape must redden the rule. Both are inline --
    // a case-arm and an `||`-guarded group -- exactly the blind spot the
    // doc's own "What is NOT claimed" section disclosed for the
    // first-token-of-line scan. `split_shell_statements` closes it.
    let gate = repo_text("docker/qemu/run-aarch64-tty-oracle-gate.sh");
    assert!(
        verdict_trap_has_no_preempting_exit(&gate).is_ok(),
        "run-aarch64-tty-oracle-gate.sh must be clean before mutation"
    );

    // Case-arm form: `*) echo "..."; false ;;` reverted to
    // `*) echo "..."; exit 1 ;;`.
    let case_arm_reverted = gate.replacen(
        r#"*) echo "FAIL: unknown argument: $1"; false ;;"#,
        r#"*) echo "FAIL: unknown argument: $1"; exit 1 ;;"#,
        1,
    );
    assert_ne!(case_arm_reverted, gate, "case-arm mutation must apply");
    let result = verdict_trap_has_no_preempting_exit(&case_arm_reverted);
    assert!(
        result.is_err(),
        "a case-arm `exit 1` must redden the widened rule"
    );
    assert!(
        result.unwrap_err().contains("exit 1"),
        "the reddened reason should name the planted exit"
    );

    // `||`-guarded group form: `[ ... ] || { echo "..."; false; }` reverted
    // to `[ ... ] || { echo "..."; exit 1; }`.
    let or_group_reverted = gate.replacen(
        r#"[ "$BOOTS" -ge 1 ] || { echo "FAIL: --boots must be at least 1"; false; }"#,
        r#"[ "$BOOTS" -ge 1 ] || { echo "FAIL: --boots must be at least 1"; exit 1; }"#,
        1,
    );
    assert_ne!(or_group_reverted, gate, "||-group mutation must apply");
    let result = verdict_trap_has_no_preempting_exit(&or_group_reverted);
    assert!(
        result.is_err(),
        "an ||-guarded group's `exit 1` must redden the widened rule"
    );
    assert!(
        result.unwrap_err().contains("exit 1"),
        "the reddened reason should name the planted exit"
    );
}

/// #825: a script under `docker/qemu/` or `scripts/` writes its per-run
/// evidence (serial captures, ext2 copies, results) to a fixed `/tmp/breenix*`
/// path and then `rm -rf`s that same path on entry, two concurrent
/// invocations on one host -- two worktrees, two agents -- delete and
/// rewrite each other's in-flight output. #825's own report reads a false
/// 18/20 red produced exactly this way. `BREENIX_GATE_TMP` (default `/tmp`,
/// validated absolute) is the fix PR #801 gave eight x86 gate scripts for
/// #797 and this branch gives the aarch64 family for #825: every per-run
/// path is built under it instead of a bare `/tmp` literal.
///
/// This finds the LAST literal assignment (`VAR="literal"`, an optional
/// leading `local ` stripped, no `$(...)` or other `$` substitution in the
/// value) textually BEFORE each `rm -rf "$VAR..."` line, in script order --
/// not the script's last assignment of that name overall, so a value
/// reassigned after the `rm -rf` (as several of these scripts do inside a
/// per-iteration loop) does not hide the one actually deleted. A hit is a
/// value starting with `/tmp/breenix` that carries no `$$` (the PID
/// disambiguator three sibling scripts already use safely, and that this
/// PR left alone for exactly that reason) in a script whose full text does
/// not mention `BREENIX_GATE_TMP` -- a script that has adopted the
/// convention anywhere is not, by definition, missing it.
fn shell_literal_assignment(line: &str) -> Option<(&str, String)> {
    let mut rest = line.trim_start();
    if rest.starts_with('#') {
        return None;
    }
    if let Some(stripped) = rest.strip_prefix("local ") {
        rest = stripped.trim_start();
    }
    let eq = rest.find('=')?;
    let name = &rest[..eq];
    let mut chars = name.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    if !first_ok || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let value_part = &rest[eq + 1..];
    let value = if let Some(after_quote) = value_part.strip_prefix('"') {
        let end = after_quote.find('"')?;
        &after_quote[..end]
    } else {
        value_part
            .split_whitespace()
            .next()
            .unwrap_or(value_part)
    };
    Some((name, value.to_string()))
}

fn rm_rf_target_var(line: &str) -> Option<&str> {
    let after = line.trim_start().strip_prefix("rm -rf \"$")?;
    let end = after
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(after.len());
    if end == 0 {
        None
    } else {
        Some(&after[..end])
    }
}

/// Returns the offending `(variable, literal value)` if `script` `rm -rf`s a
/// variable whose most recent prior literal assignment is a fixed
/// `/tmp/breenix*` path, in a script that carries no `BREENIX_GATE_TMP`
/// support anywhere.
fn fixed_tmp_rm_rf_violation(script: &str) -> Option<(String, String)> {
    if script.contains("BREENIX_GATE_TMP") {
        return None;
    }
    let mut assigns: BTreeMap<&str, String> = BTreeMap::new();
    for line in script.lines() {
        if let Some((name, value)) = shell_literal_assignment(line) {
            assigns.insert(name, value);
        }
        if let Some(var) = rm_rf_target_var(line) {
            if let Some(value) = assigns.get(var) {
                if value.starts_with("/tmp/breenix") && !value.contains("$$") {
                    return Some((var.to_string(), value.clone()));
                }
            }
        }
    }
    None
}

#[test]
fn gate_scripts_route_per_run_output_under_breenix_gate_tmp() {
    let scripts = gate_and_utility_shell_scripts();

    // Anti-vacuity floor: a census of scripts under docker/qemu/ and
    // scripts/ that already carry BREENIX_GATE_TMP support, measured at 22
    // when this ratchet shipped (8 from #797's PR #801 -- 4 from its
    // original commit, 4 more the R157/F1 review round added -- plus 1
    // more, run-aarch64-testing-profile-boot-test.sh, from the unrelated
    // #763, and 13 this branch gave #825's aarch64 family) -- not a
    // closed name list, free to grow as more scripts adopt the
    // convention.
    let compliant = scripts
        .iter()
        .filter(|(_, text)| text.contains("BREENIX_GATE_TMP"))
        .count();
    assert!(
        compliant >= 22,
        "only {compliant} script(s) under docker/qemu/ or scripts/ carry BREENIX_GATE_TMP support; expected at least 22"
    );

    let mut violations = Vec::new();
    for (path, text) in &scripts {
        if let Some((var, value)) = fixed_tmp_rm_rf_violation(text) {
            violations.push(format!(
                "{path}: rm -rf \"${var}\" deletes and recreates the fixed path {value}, with no BREENIX_GATE_TMP support anywhere in the script"
            ));
        }
    }
    assert!(
        violations.is_empty(),
        "gate script(s) still write per-run evidence under a private-collision fixed /tmp path (#825):\n{}",
        violations.join("\n")
    );
}

#[test]
fn fixed_tmp_rm_rf_violation_rule_is_not_vacuous() {
    // The rule must actually find the shape it claims to, on a script this
    // branch fixed -- reconstructed as it read on origin/main before the
    // fix, not the compliant text now in the tree, so this exercises the
    // PREDICATE itself, not just today's already-compliant tree.
    let pre_fix = "#!/bin/bash\nset -e\nOUTPUT_DIR=\"/tmp/breenix_aarch64_stability\"\nrm -rf \"$OUTPUT_DIR\"\nmkdir -p \"$OUTPUT_DIR\"\n";
    let hit = fixed_tmp_rm_rf_violation(pre_fix);
    assert_eq!(
        hit,
        Some(("OUTPUT_DIR".to_string(), "/tmp/breenix_aarch64_stability".to_string())),
        "the predicate must name the fixed path a bare-/tmp script rm -rf's"
    );

    // The fixed shape (this PR's own pattern) must NOT be flagged.
    let fixed = "#!/bin/bash\nset -e\nBREENIX_GATE_TMP=\"${BREENIX_GATE_TMP:-/tmp}\"\nOUTPUT_DIR=\"$BREENIX_GATE_TMP/breenix_aarch64_stability\"\nrm -rf \"$OUTPUT_DIR\"\nmkdir -p \"$OUTPUT_DIR\"\n";
    assert_eq!(
        fixed_tmp_rm_rf_violation(fixed),
        None,
        "a script whose OUTPUT_DIR is built from BREENIX_GATE_TMP must not be flagged"
    );

    // The $$-disambiguated shape (the three sibling scripts this PR left
    // alone) must also NOT be flagged, even without BREENIX_GATE_TMP.
    let pid_disambiguated = "#!/bin/bash\nset -e\nOUTPUT_DIR=\"/tmp/breenix_aarch64_test_$$\"\nrm -rf \"$OUTPUT_DIR\"\nmkdir -p \"$OUTPUT_DIR\"\n";
    assert_eq!(
        fixed_tmp_rm_rf_violation(pid_disambiguated),
        None,
        "a $$-disambiguated OUTPUT_DIR must not be flagged -- it cannot collide"
    );

    // ANTI-VACUITY: reintroduce exactly the fixed /tmp write this PR removed
    // from the real gate script's real text -- the WHOLE added block, not
    // just the OUTPUT_DIR line, since a script that still declares
    // BREENIX_GATE_TMP anywhere is exempt by this rule's own definition
    // (a script that has adopted the convention anywhere is not missing
    // it) -- and confirm the whole-suite rule reddens by name, not a
    // synthetic string, the actual file this branch changed.
    let real_fixed = repo_text("docker/qemu/run-aarch64-stability-test.sh");
    assert!(
        fixed_tmp_rm_rf_violation(&real_fixed).is_none(),
        "run-aarch64-stability-test.sh must be clean before mutation"
    );
    let added_guard = "# #825: two concurrent runs of this gate on the same host each hardcoded the\n# identical /tmp/breenix_aarch64_stability path, so one run's rm -rf/mkdir\n# could delete and rewrite another run's in-flight boot output. Defaulting\n# to /tmp keeps a caller that leaves it unset byte-identical; a concurrent-lane\n# launcher sets this to a per-worktree directory instead.\nBREENIX_GATE_TMP=\"${BREENIX_GATE_TMP:-/tmp}\"\n# Must be absolute: a relative value would resolve against whatever\n# directory happens to be current when it is read (the same F6 guard PR\n# #801 gave the x86 gate scripts for #797).\ncase \"$BREENIX_GATE_TMP\" in\n    /*) ;;\n    *) echo \"FAIL: BREENIX_GATE_TMP must be an absolute path, got: $BREENIX_GATE_TMP\"; exit 1 ;;\nesac\n\n";
    assert!(
        real_fixed.contains(added_guard),
        "the reconstructed added-block text must match the real file, or this mutation proves nothing"
    );
    let mutated = real_fixed.replacen(added_guard, "", 1).replacen(
        "OUTPUT_DIR=\"$BREENIX_GATE_TMP/breenix_aarch64_stability\"",
        "OUTPUT_DIR=\"/tmp/breenix_aarch64_stability\"",
        1,
    );
    assert_ne!(mutated, real_fixed, "mutation must apply");
    let reddened = fixed_tmp_rm_rf_violation(&mutated);
    assert_eq!(
        reddened,
        Some((
            "OUTPUT_DIR".to_string(),
            "/tmp/breenix_aarch64_stability".to_string()
        )),
        "reintroducing the fixed /tmp write must redden the rule by the exact variable and path"
    );
}

/// ANTI-VACUITY — the `coreproof_mut_*` exemption cannot hide a real regression.
///
/// `code_mask` in this file masks out the core-proof harness's compiled-out
/// mutation legs, so a leg no production build compiles cannot redden a ratchet
/// that polices what production compiles. An exemption is only safe if it is
/// exactly as narrow as it claims, so both directions are proven here on
/// synthetic sources: with the positive attribute the construct is invisible,
/// and WITHOUT it the identical text is visible again. The second half is the
/// one that matters — it is the case where a genuine regression is dressed up as
/// a mutation leg, and it must still fire.
///
/// The `#[cfg(not(feature = "coreproof_mut_…"))]` arm guards the production code
/// itself; masking that would switch the ratchet off rather than narrow it, so
/// it is checked to be visible too.
#[test]
fn the_mutation_leg_exemption_is_exactly_as_narrow_as_it_claims() {
    let gated = concat!(
        "fn release(threads: Vec<Box<Thread>>) {\n",
        "    #[cfg(feature = \"coreproof_mut_masked_lock\")]\n",
        "    drop(threads);\n",
        "    #[cfg(not(feature = \"coreproof_mut_masked_lock\"))]\n",
        "    without_interrupts(|| {\n",
        "        drop(threads);\n",
        "    });\n",
        "}\n",
    );
    let gated_mask = code_mask(gated);
    assert_eq!(
        count_occurrences(gated, &gated_mask, "drop("),
        1,
        "the cfg-gated leg and the production arm are both visible, so a law \
         counting this construct counts one that never compiles"
    );
    assert_eq!(
        count_occurrences(gated, &gated_mask, "without_interrupts("),
        1,
        "the production `#[cfg(not(feature = \"coreproof_mut_…\"))]` arm was \
         masked out; that switches the ratchet off rather than narrowing it"
    );

    let ungated = concat!(
        "fn release(threads: Vec<Box<Thread>>) {\n",
        "    drop(threads);\n",
        "    without_interrupts(|| {\n",
        "        drop(threads);\n",
        "    });\n",
        "}\n",
    );
    let ungated_mask = code_mask(ungated);
    assert_eq!(
        count_occurrences(ungated, &ungated_mask, "drop("),
        2,
        "an UNGATED extra drop is invisible: the exemption has grown wider than \
         the mutation legs and a real regression could now pass"
    );

    let combinator_gated = concat!(
        "fn release(threads: Vec<Box<Thread>>) {\n",
        "    #[cfg(any(feature = \"coreproof_mut_x\", feature = \"coreproof_mut_y\"))]\n",
        "    drop(threads);\n",
        "}\n",
    );
    let combinator_gated_mask = code_mask(combinator_gated);
    assert_eq!(
        count_occurrences(combinator_gated, &combinator_gated_mask, "drop("),
        0,
        "the cfg(any(...))-gated mutation leg is visible, so a law counting this \
         construct counts one that never compiles"
    );

    let combinator_ungated = concat!(
        "fn release(threads: Vec<Box<Thread>>) {\n",
        "    drop(threads);\n",
        "}\n",
    );
    let combinator_ungated_mask = code_mask(combinator_ungated);
    assert_eq!(
        count_occurrences(combinator_ungated, &combinator_ungated_mask, "drop("),
        1,
        "an UNGATED construct matching the combinator leg is invisible: the \
         exemption has grown wider than the mutation legs and a real regression \
         could now pass"
    );

    let component_gated = concat!(
        "fn schedule() {\n",
        "    #[cfg(feature = \"coreproof_component_c\")]\n",
        "    crate::proof_point!(PreDispatchMask);\n",
        "}\n",
    );
    let component_gated_mask = code_mask(component_gated);
    assert_eq!(
        count_occurrences(component_gated, &component_gated_mask, "proof_point!("),
        0,
        "the cfg-gated coreproof component construct is visible, so a law \
         checking adjacency sees a proof point that never compiles"
    );

    let component_ungated = concat!(
        "fn schedule() {\n",
        "    crate::proof_point!(PreDispatchMask);\n",
        "}\n",
    );
    let component_ungated_mask = code_mask(component_ungated);
    assert_eq!(
        count_occurrences(component_ungated, &component_ungated_mask, "proof_point!("),
        1,
        "an UNGATED coreproof component construct is invisible: the exemption \
         has grown wider than the proof-only code and a real regression could \
         now pass"
    );

    let mixed_predicate = concat!(
        "fn release(threads: Vec<Box<Thread>>) {\n",
        "    #[cfg(any(feature = \"coreproof_mut_x\", feature = \"totally_unrelated_feature\"))]\n",
        "    drop(threads);\n",
        "}\n",
    );
    let mixed_predicate_mask = code_mask(mixed_predicate);
    assert_eq!(
        count_occurrences(mixed_predicate, &mixed_predicate_mask, "drop("),
        1,
        "a construct gated by a predicate that mixes coreproof and unrelated \
         features was masked: the exemption guessed at intent and grew wider \
         than coreproof-only predicates"
    );

    let spaced_negation = concat!(
        "fn schedule() {\n",
        "    #[cfg(not (feature = \"coreproof_component_c\"))]\n",
        "    crate::proof_point!(ProductionArm);\n",
        "}\n",
    );
    let spaced_negation_mask = code_mask(spaced_negation);
    assert_eq!(
        count_occurrences(spaced_negation, &spaced_negation_mask, "proof_point!("),
        1,
        "a negated production arm was masked merely because whitespace separated \
         `not` from its predicate"
    );

    let non_coreproof_alternative = concat!(
        "fn schedule() {\n",
        "    #[cfg(any(feature = \"coreproof_component_c\", target_arch = \"aarch64\"))]\n",
        "    crate::proof_point!(MixedAlternative);\n",
        "}\n",
    );
    let non_coreproof_alternative_mask = code_mask(non_coreproof_alternative);
    assert_eq!(
        count_occurrences(
            non_coreproof_alternative,
            &non_coreproof_alternative_mask,
            "proof_point!(",
        ),
        1,
        "a predicate which can be true without coreproof was masked"
    );

    let gated_item_followed_by_production = concat!(
        "#[cfg(feature = \"coreproof_component_c\")]\n",
        "pub fn coreproof_probe() {\n",
        "    coreproof_only_marker();\n",
        "}\n",
        "pub fn production_probe() {\n",
        "    production_marker();\n",
        "}\n",
    );
    let gated_item_mask = code_mask(gated_item_followed_by_production);
    assert_eq!(
        count_occurrences(
            gated_item_followed_by_production,
            &gated_item_mask,
            "coreproof_only_marker(",
        ),
        0,
        "a coreproof-gated braced item remained visible"
    );
    assert_eq!(
        count_occurrences(
            gated_item_followed_by_production,
            &gated_item_mask,
            "production_marker(",
        ),
        1,
        "masking one coreproof-gated braced item consumed the production item \
         that follows it"
    );

    let ungated_item = gated_item_followed_by_production
        .replacen("#[cfg(feature = \"coreproof_component_c\")]\n", "", 1);
    let ungated_item_mask = code_mask(&ungated_item);
    assert_eq!(
        count_occurrences(
            &ungated_item,
            &ungated_item_mask,
            "coreproof_only_marker(",
        ),
        1,
        "the same braced item without its coreproof attribute is invisible"
    );

    let base_coreproof_harness_item = concat!(
        "#[cfg(feature = \"coreproof\")]\n",
        "pub fn block_current_coreproof_probe() {\n",
        "    harness_inventory_marker();\n",
        "}\n",
    );
    let base_coreproof_harness_mask = code_mask(base_coreproof_harness_item);
    assert_eq!(
        count_occurrences(
            base_coreproof_harness_item,
            &base_coreproof_harness_mask,
            "harness_inventory_marker(",
        ),
        1,
        "the base coreproof harness was masked even though structural ratchets \
         intentionally inventory its APIs"
    );

    // And the exemption must actually apply to something in the sources this
    // file reads, or this file's half of it proves nothing.
    let mut seen = 0usize;
    for path in MUTATION_LEG_SOURCES {
        let source = repo_text(path);
        seen += mutation_leg_mask::mutation_gated_spans(&source, &raw_code_mask(&source)).len();
    }
    assert!(
        seen > 0,
        "none of this ratchet's sources carries a cfg-gated mutation leg, though \
         kernel/src/proof/mutations.rs says they should"
    );
}

/// Count masked-in occurrences of `needle`, for the exemption proof above.
fn count_occurrences(source: &str, mask: &[bool], needle: &str) -> usize {
    source
        .match_indices(needle)
        .filter(|(index, _)| mask.get(*index).copied().unwrap_or(false))
        .count()
}

// ---------------------------------------------------------------------------
// #812 -- the non-blocking PROCESS_MANAGER acquisition masks local interrupts
// ---------------------------------------------------------------------------
//
// `crate::process::try_manager()` used to change no interrupt state at all,
// while `manager()` and `with_process_manager()` both mask around the whole
// hold. On aarch64 a syscall body runs IRQ-unmasked, so a `try_manager()`
// holder could take an IRQ whose exit path runs the NetRx softirq on the same
// CPU, and that softirq acquires the same lock through the BLOCKING accessor.
// `spin::Mutex` is not reentrant: the CPU waits for a lock it already owns.
//
// The repair is on the holder side, so the shape that has to stay true is:
// each architecture arm of `try_manager()` saves and masks the local interrupt
// state BEFORE its `try_lock`, restores it on the failed-acquire arm, and the
// guard restores it on drop AFTER releasing the mutex -- the same
// release-then-restore ordering `ProcessManagerGuard::drop` already documents.
//
// The arch arms are derived from the target specifications this kernel is
// built for, not listed here, so an arm added later is swept in and an arm
// silently deleted reddens rather than passing.
//
// Limits, named rather than discovered later. The mask recogniser trusts
// spellings: `daifset`/`msr daif` for aarch64 and
// `arch_disable_interrupts`/`arch_enable_interrupts` for x86_64, matched over
// comment-stripped text. It does not resolve them, and the aarch64 spellings
// live inside `asm!` string literals, so this ratchet reads raw text with
// comments removed rather than the code mask the scheduler ratchet uses.
// Synchronous exceptions are outside the model for the same reason they are
// there: `msr daifset` masks I/F, not a data abort.

const PM_ACCESSOR_PATH: &str = "kernel/src/process/mod.rs";

/// Text with line and block comments removed, string literals kept.
///
/// The aarch64 mask and restore are `asm!` operands, so they are inside string
/// literals; stripping only comments keeps them visible while still refusing
/// to let a commented-out instruction satisfy the shape.
fn comment_stripped(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'/') {
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'*') {
            index += 2;
            while index < bytes.len()
                && !(bytes[index] == b'*' && bytes.get(index + 1) == Some(&b'/'))
            {
                index += 1;
            }
            index = (index + 2).min(bytes.len());
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Each architecture this kernel is built for, read from the target
/// specifications at the repository root.
fn built_target_arches() -> BTreeSet<String> {
    let mut arches = BTreeSet::new();
    for entry in fs::read_dir(repo_root()).expect("read repository root") {
        let path = entry.expect("read repository root entry").path();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        let Some(name) = name else { continue };
        if !name.ends_with(".json") || !name.contains("breenix") {
            continue;
        }
        let text = fs::read_to_string(&path).expect("read target specification");
        let Some(field) = text.split("\"arch\"").nth(1) else {
            continue;
        };
        let Some(open) = field.find('"') else { continue };
        let rest = &field[open + 1..];
        let Some(close) = rest.find('"') else { continue };
        arches.insert(rest[..close].to_string());
    }
    arches
}

/// The brace-matched body that follows the first occurrence of `anchor`.
fn block_after<'a>(source: &'a str, anchor: &str) -> &'a str {
    let mask = raw_code_mask(source);
    let offsets = code_offsets(source, &mask, anchor);
    assert_eq!(
        offsets.len(),
        1,
        "expected exactly one `{anchor}` in {PM_ACCESSOR_PATH}, found {}",
        offsets.len()
    );
    braced_block(source, &mask, offsets[0]).unwrap_or_else(|| panic!("unbalanced block at {anchor}"))
}

/// The `#[cfg(target_arch = "<arch>")]` arm inside `block`, attribute included.
fn arch_arm<'a>(block: &'a str, arch: &str) -> Option<&'a str> {
    let mask = raw_code_mask(block);
    let attribute = format!("#[cfg(target_arch = \"{arch}\")]");
    let offset = *code_offsets(block, &mask, &attribute).first()?;
    braced_block(block, &mask, offset)
}

/// The interrupt save, mask and restore spellings for one architecture.
fn irq_state_vocabulary(arch: &str) -> Option<(&'static str, &'static str, &'static str)> {
    match arch {
        "aarch64" => Some(("mrs", "daifset", "msr daif,")),
        "x86_64" => Some((
            "arch_interrupts_enabled",
            "arch_disable_interrupts",
            "arch_enable_interrupts",
        )),
        _ => None,
    }
}

/// Rows describing what each `try_manager()` arch arm does, and the failures.
struct TryManagerShape {
    rows: Vec<String>,
    failures: Vec<String>,
}

fn try_manager_irq_shape(process_mod: &str) -> TryManagerShape {
    let mut rows = Vec::new();
    let mut failures = Vec::new();

    let arches = built_target_arches();
    assert!(
        arches.len() >= 2,
        "target-specification census found {} arch(es); the census is vacuous",
        arches.len()
    );

    let accessor = comment_stripped(block_after(process_mod, "fn try_manager"));
    let guard_struct = comment_stripped(block_after(process_mod, "struct TryProcessManagerGuard"));
    let drop_impl = comment_stripped(block_after(process_mod, "impl Drop for TryProcessManagerGuard"));
    let drop_body = comment_stripped(block_after(&drop_impl, "fn drop"));

    let release = drop_body.find("ManuallyDrop::drop");
    if release.is_none() {
        failures.push("TryProcessManagerGuard::drop never releases the mutex".to_string());
    }

    for arch in &arches {
        let Some((save, mask, restore)) = irq_state_vocabulary(arch) else {
            failures.push(format!(
                "no interrupt-state vocabulary for target arch `{arch}`; \
                 teach this ratchet before shipping that arm"
            ));
            continue;
        };

        let Some(arm) = arch_arm(&accessor, arch) else {
            failures.push(format!(
                "try_manager() has no #[cfg(target_arch = \"{arch}\")] arm"
            ));
            continue;
        };

        let Some(acquire) = arm.find("try_lock") else {
            failures.push(format!("try_manager()'s {arch} arm takes no try_lock"));
            continue;
        };

        let saved = arm[..acquire].contains(save);
        let masked = arm[..acquire].contains(mask);
        let restored_on_failure = arm[acquire..].contains(restore);
        let field = guard_struct.contains(&format!("#[cfg(target_arch = \"{arch}\")]"));
        let restored_on_drop = drop_body
            .find(restore)
            .is_some_and(|at| release.is_some_and(|released| released < at));

        rows.push(format!(
            "try_manager {arch}: saved={saved} masked_before_try_lock={masked} \
             restored_on_failed_acquire={restored_on_failure} guard_saves_state={field} \
             restored_after_release={restored_on_drop}"
        ));

        if !saved {
            failures.push(format!(
                "try_manager()'s {arch} arm does not save the interrupt state before acquiring"
            ));
        }
        if !masked {
            failures.push(format!(
                "try_manager()'s {arch} arm does not mask interrupts before its try_lock"
            ));
        }
        if !restored_on_failure {
            failures.push(format!(
                "try_manager()'s {arch} arm does not restore the interrupt state when the \
                 try_lock fails"
            ));
        }
        if !field {
            failures.push(format!(
                "TryProcessManagerGuard carries no {arch} saved-interrupt-state field"
            ));
        }
        if !restored_on_drop {
            failures.push(format!(
                "TryProcessManagerGuard::drop does not restore the {arch} interrupt state \
                 after releasing the mutex"
            ));
        }
    }

    TryManagerShape { rows, failures }
}

/// #812: `try_manager()` is a MASKED acquisition on each architecture arm, so
/// the two `PROCESS_MANAGER` acquisition modes differ only in whether they
/// block.
///
/// This is the holder-side property the repair rests on. Without it a
/// preempt-disabled, IRQ-unmasked syscall body can be interrupted while it owns
/// the lock, and that interrupt's exit path blocks on the same lock.
#[test]
fn try_manager_is_a_masked_acquisition_on_every_arch() {
    let process_mod = repo_text(PM_ACCESSOR_PATH);
    let shape = try_manager_irq_shape(&process_mod);
    for row in &shape.rows {
        eprintln!("{row}");
    }
    for failure in &shape.failures {
        eprintln!("try_manager IRQ shape: {failure}");
    }
    assert!(
        !shape.rows.is_empty(),
        "no try_manager() arch arm was censused, so this ratchet asserts nothing"
    );
    assert!(
        shape.failures.is_empty(),
        "{} #812 shape failure(s) in try_manager()/TryProcessManagerGuard",
        shape.failures.len()
    );
}

/// Red and green legs for `try_manager_is_a_masked_acquisition_on_every_arch`.
///
/// Each leg reinstates one half of #812 in an in-memory copy of the accessor
/// and requires the census to move. A leg whose mutation does not change the
/// source text fails on its `assert_ne!` before it can pass vacuously.
#[test]
fn try_manager_mask_ratchet_is_not_vacuous() {
    let process_mod = repo_text(PM_ACCESSOR_PATH);

    // Control leg. Without a green baseline a red leg could be reporting a
    // failure the tree already had.
    assert!(
        try_manager_irq_shape(&process_mod).failures.is_empty(),
        "baseline census is not green, so no red leg below proves anything"
    );

    let accessor = block_after(&process_mod, "fn try_manager").to_string();
    let drop_impl = block_after(&process_mod, "impl Drop for TryProcessManagerGuard").to_string();

    // The ordering half of `restored_after_release` needs a leg that keeps the
    // release call and moves it, not one that removes it: a mutation that loses
    // the release reddens on the release-presence failure whatever the ordering
    // is, so it reads release presence rather than ordering. This one lifts the
    // release block out and re-inserts it below both restores, which is the
    // regression shape the guard's comment warns against. The x86 deferred
    // reschedule-IPI send follows the release and moves with it.
    let release_block = "        unsafe {\n            core::mem::ManuallyDrop::drop(&mut self.guard);\n        }\n        #[cfg(target_arch = \"x86_64\")]\n        crate::task::scheduler::send_deferred_resched_ipis();\n\n";
    let x86_restore_block = "        #[cfg(target_arch = \"x86_64\")]\n        if self.interrupts_were_enabled {\n            unsafe {\n                crate::arch_enable_interrupts();\n            }\n        }\n";
    let reordered_drop = drop_impl
        .replacen(release_block, "", 1)
        .replacen(
            x86_restore_block,
            &format!("{x86_restore_block}\n{release_block}"),
            1,
        );
    assert!(
        reordered_drop.contains("core::mem::ManuallyDrop::drop"),
        "the reorder leg lost the release call, so it would redden for the wrong reason"
    );
    let released_at = reordered_drop
        .find("core::mem::ManuallyDrop::drop")
        .expect("reordered drop still releases");
    for restore in ["msr daif,", "crate::arch_enable_interrupts()"] {
        let restored_at = reordered_drop
            .find(restore)
            .unwrap_or_else(|| panic!("reordered drop lost the `{restore}` restore"));
        assert!(
            restored_at < released_at,
            "the reorder leg did not move the release below `{restore}`"
        );
    }

    let legs: [(&str, String, &str); 6] = [
        (
            "aarch64 mask deleted from the acquisition",
            process_mod.replacen(
                &accessor,
                &accessor.replacen(
                    "core::arch::asm!(\"msr daifset, #0xf\", options(nomem, nostack));",
                    "",
                    1,
                ),
                1,
            ),
            "does not mask interrupts before its try_lock",
        ),
        (
            "x86_64 mask deleted from the acquisition",
            process_mod.replacen(
                &accessor,
                &accessor.replacen("crate::arch_disable_interrupts();", "", 1),
                1,
            ),
            "does not mask interrupts before its try_lock",
        ),
        (
            "aarch64 failed-acquire restore deleted",
            process_mod.replacen(
                &accessor,
                &accessor.replacen(
                    "core::arch::asm!(\n                    \"msr daif, {}\",\n                    in(reg) saved_daif,\n                    options(nomem, nostack)\n                );",
                    "",
                    1,
                ),
                1,
            ),
            "does not restore the interrupt state when the",
        ),
        (
            "x86_64 restore deleted from the guard drop",
            process_mod.replacen(
                &drop_impl,
                &drop_impl.replacen("crate::arch_enable_interrupts();", "", 1),
                1,
            ),
            "does not restore the x86_64 interrupt state",
        ),
        (
            "the release call renamed out of the guard drop",
            process_mod.replacen(
                &drop_impl,
                &drop_impl.replacen("ManuallyDrop::drop", "zz_not_a_release_call", 1),
                1,
            ),
            "never releases the mutex",
        ),
        (
            "the release moved below both restores in the guard drop",
            process_mod.replacen(&drop_impl, &reordered_drop, 1),
            "after releasing the mutex",
        ),
    ];

    for (leg, mutated, expected) in legs {
        assert_ne!(
            mutated, process_mod,
            "leg `{leg}` changed no source text; re-derive its anchor"
        );
        let shape = try_manager_irq_shape(&mutated);
        assert!(
            shape
                .failures
                .iter()
                .any(|failure| failure.contains(expected)),
            "leg `{leg}` did not redden the census; failures were {:?}",
            shape.failures
        );
    }
}

#[test]
fn code_mask_raw_string_close_preserves_next_byte() {
    // serial_println! is a forbidden hot-path spelling used by this suite.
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

#[test]
fn function_body_raw_string_close_preserves_next_byte() {
    for literal in [
        r##"r"x""##,
        r##"r#"x"#"##,
        r####"r##"x"##"####,
        r#####"r###"x"###"#####,
    ] {
        let fixture = format!("fn a() {{ let s = {literal}}} fn b() {{ CANARY }}");
        let a = function_body(&fixture, "a");
        assert_eq!(a, format!("fn a() {{ let s = {literal}}}"));
        assert!(a.ends_with('}'));
        assert!(!a.contains("CANARY"));
        assert_eq!(function_body(&fixture, "b"), "fn b() { CANARY }");
    }
}

/// Every path that builds a process from an image and inserts its row must hold
/// unpublished-construction ownership across the whole fallible middle (issue
/// 588): UnpublishedPageTable before a local Process exists, UnpublishedProcess
/// after, and a commit that disarms the release only at the row insert.
/// claim-lint:ok: planning/green-program/process/588-UNPUBLISHED-CONSTRUCTION-2026-09-07.md (#588)
///
/// The census is shape-derived: a builder is a function in the process manager
/// that loads an ELF into a page table and inserts a process row. Removing the
/// guard does not remove a function from that census, so the mutations below
/// redden rather than vacuously pass.
fn validate_unpublished_construction_ownership(manager: &str) -> Result<(), Vec<String>> {
    let bodies = module_function_bodies(manager);
    let mut builders: Vec<(String, &str)> = Vec::new();
    for (name, candidates) in bodies.iter() {
        for body in candidates {
            let mask = code_mask(body);
            let loads_image = !call_offsets(body, &mask, "load_elf_into_page_table").is_empty();
            let inserts_row = process_row_map_mutation_offsets(body, &mask)
                .iter()
                .any(|(_, method)| method == "insert");
            if loads_image && inserts_row {
                builders.push((name.clone(), *body));
            }
        }
    }

    let mut failures = Vec::new();
    check(
        &mut failures,
        "process-builder census did not resolve exactly four image-loading row builders",
        builders.len() == 4,
    );

    for (name, body) in builders {
        let mask = code_mask(body);
        let carriers = code_offsets(body, &mask, "UnpublishedPageTable::new(");
        let raw_tables = code_offsets(body, &mask, "ProcessPageTable::new(");
        let publishes = code_offsets(body, &mask, ".publish()");
        let guards = code_offsets(body, &mask, "UnpublishedProcess::new(");
        let commits = code_offsets(body, &mask, "unpublished.commit()");
        let inserts: Vec<usize> = process_row_map_mutation_offsets(body, &mask)
            .into_iter()
            .filter_map(|(offset, method)| (method == "insert").then_some(offset))
            .collect();

        check(
            &mut failures,
            &format!("{name} does not wrap its one page-table construction in an unpublished carrier"),
            carriers.len() == 1 && raw_tables.len() == 1 && carriers[0] < raw_tables[0],
        );
        check(
            &mut failures,
            &format!("{name} does not publish the carrier into the process exactly once"),
            publishes.len() == 1,
        );
        check(
            &mut failures,
            &format!("{name} does not arm exactly one unpublished-construction guard"),
            guards.len() == 1,
        );
        check(
            &mut failures,
            &format!("{name} does not insert its row through the guard commit"),
            commits.len() == 1 && inserts.len() == 1,
        );
        if carriers.len() != 1
            || raw_tables.len() != 1
            || publishes.len() != 1
            || guards.len() != 1
            || commits.len() != 1
            || inserts.len() != 1
        {
            continue;
        }

        check(
            &mut failures,
            &format!("{name} arms its guard before it publishes the carrier"),
            publishes[0] < guards[0] && guards[0] < commits[0],
        );
        check(
            &mut failures,
            &format!("{name} commits the guard somewhere other than its row insert"),
            commits[0] > inserts[0] && commits[0] < statement_end(body, &mask, inserts[0]),
        );

        let carrier_span = &body[carriers[0]..publishes[0]];
        let guard_span = &body[guards[0]..inserts[0]];
        check(
            &mut failures,
            &format!("{name} carries no fallible step under the unpublished page table"),
            code_offsets(carrier_span, &code_mask(carrier_span), ")?").len() >= 1,
        );
        check(
            &mut failures,
            &format!("{name} carries no fallible step under the construction guard"),
            code_offsets(guard_span, &code_mask(guard_span), ")?").len() >= 1,
        );

        // The window between the publish and the construction guard arming
        // must itself carry no fallible step: this is the property the
        // module doc and commit message both claim ("between them there is
        // no fallible step") but that carrier_span/guard_span leave
        // uninspected, since neither spans from publishes[0] to guards[0].
        let unguarded_gap = &body[publishes[0]..guards[0]];
        check(
            &mut failures,
            &format!("{name} has a fallible step between the publish and the construction guard"),
            code_offsets(unguarded_gap, &code_mask(unguarded_gap), ")?").is_empty(),
        );
    }

    failures.is_empty().then_some(()).ok_or(failures)
}

#[test]
fn fallible_process_construction_holds_unpublished_ownership() {
    let sources = rust_sources_below("kernel/src");
    let manager = source(&sources, "kernel/src/process/manager.rs");
    if let Err(failures) = validate_unpublished_construction_ownership(manager) {
        panic!("{}", failures.join("\n"));
    }

    // Drop the guard on one path: nothing then owns the address space between
    // the publish and the row insert, which is the defect issue 588 reports.
    // claim-lint:ok: planning/green-program/process/588-UNPUBLISHED-CONSTRUCTION-2026-09-07.md (#588)
    let unguarded = manager.replacen(
        "UnpublishedProcess::new(",
        "core::convert::identity(",
        1,
    );
    assert_ne!(unguarded, manager, "construction-guard removal anchor");
    let unguarded_failures = validate_unpublished_construction_ownership(&unguarded)
        .expect_err("a builder with no construction guard escaped the ownership ratchet");
    eprintln!("588 guard-removal mutation:\n{}", unguarded_failures.join("\n"));

    // Un-carry the page table: the ELF load and the kernel-mapping restore run
    // over a plain box again, so a failure there drops the root Undecided.
    let uncarried = manager.replacen(
        "UnpublishedPageTable::new(",
        "alloc::boxed::Box::new(",
        1,
    );
    assert_ne!(uncarried, manager, "unpublished-carrier removal anchor");
    let uncarried_failures = validate_unpublished_construction_ownership(&uncarried)
        .expect_err("a builder with an uncarried page table escaped the ownership ratchet");
    eprintln!("588 carrier-removal mutation:\n{}", uncarried_failures.join("\n"));

    // Insert the row without disarming the guard: the guard would then release
    // an address space a live row already owns.
    let uncommitted = manager.replacen(
        "self.processes.insert(pid, unpublished.commit());",
        "self.processes.insert(pid, unpublished.as_mut().clone_shape());",
        1,
    );
    assert_ne!(uncommitted, manager, "guard-commit removal anchor");
    let uncommitted_failures = validate_unpublished_construction_ownership(&uncommitted)
        .expect_err("a builder that never commits its guard escaped the ownership ratchet");
    eprintln!("588 commit-removal mutation:\n{}", uncommitted_failures.join("\n"));

    // Open a fallible step between the publish and the construction guard:
    // the address space in that window has no owner until the guard arms,
    // which the module doc and commit message both claim is unreachable
    // (E-4).
    // The publish is the address-space builder's construction (E2.8,
    // `memory::address_space::Building`), which ends at its closing `);`.
    let republished = manager.replacen(
        "Some(page_table.publish()),\n            pid.as_u64(),\n        );\n",
        "Some(page_table.publish()),\n            pid.as_u64(),\n        );\n        record_publish_watermark(pid)?;\n",
        1,
    );
    assert_ne!(republished, manager, "publish-to-guard gap mutation anchor");
    let republished_failures = validate_unpublished_construction_ownership(&republished)
        .expect_err("a fallible step between publish and the construction guard escaped the ownership ratchet");
    eprintln!("588 publish-to-guard-gap mutation:\n{}", republished_failures.join("\n"));
}

/// The census-failure message must describe both directions of a wrong count
/// (issue 588, E-9): `builders.len() == 4` is an equality, so a fifth
/// qualifying builder is just as much a failure as a third, and the message
/// must not claim "fewer than four" when there are more.
#[test]
fn process_builder_census_message_does_not_claim_fewer_when_over_four() {
    let fixture = r#"
fn builder_one() { load_elf_into_page_table(); self.processes.insert(pid, one); }
fn builder_two() { load_elf_into_page_table(); self.processes.insert(pid, two); }
fn builder_three() { load_elf_into_page_table(); self.processes.insert(pid, three); }
fn builder_four() { load_elf_into_page_table(); self.processes.insert(pid, four); }
fn builder_five() { load_elf_into_page_table(); self.processes.insert(pid, five); }
"#;
    let failures = validate_unpublished_construction_ownership(fixture)
        .expect_err("five qualifying builders must fail the four-builder census");
    let census_message =
        "process-builder census did not resolve exactly four image-loading row builders";
    assert!(
        failures.iter().any(|failure| failure == census_message),
        "expected the corrected census-count failure message, got: {failures:?}"
    );
    assert!(
        !failures.iter().any(|failure| failure.contains("fewer than four")),
        "a five-builder census must not claim \"fewer than four\": {failures:?}"
    );
}

/// `UnpublishedPageTable::from_box` was inserted between `as_mut` and
/// `publish` (issue 588, E-10) with a stray doubled blank line above it and
/// a missing blank line separating its closing brace from `publish` below.
/// Both gaps in this impl block should be exactly one blank line, not a
/// missing one and not a doubled one.
#[test]
fn unpublished_page_table_from_box_uses_single_blank_line_separators() {
    let sources = rust_sources_below("kernel/src");
    let module = source(&sources, "kernel/src/memory/process_memory.rs");

    let above = "self.page_table.as_deref_mut().expect(\"unpublished table\")\n    }\n\n    /// Take custody of a table that is already boxed";
    assert!(
        module.contains(above),
        "expected exactly one blank line between as_mut and from_box's doc comment"
    );
    let doubled_above = "self.page_table.as_deref_mut().expect(\"unpublished table\")\n    }\n\n\n    /// Take custody of a table that is already boxed";
    assert!(
        !module.contains(doubled_above),
        "doubled blank line reintroduced above from_box's doc comment"
    );

    let below = "            pid,\n        }\n    }\n\n    pub(crate) fn publish(mut self)";
    assert!(
        module.contains(below),
        "expected exactly one blank line between from_box and publish"
    );
    let glued_below = "            pid,\n        }\n    }\n    pub(crate) fn publish(mut self)";
    assert!(
        !module.contains(glued_below),
        "missing blank line reintroduced between from_box and publish"
    );
}

/// #522 C5: the boot-test phase liveness budget must be anchored at test-phase
/// entry, and the pre-test CPU bring-up watchdog must be a separately named
/// budget anchored at kernel entry. Re-anchoring the test-phase budget at
/// kernel entry reddens this test.
#[test]
fn test_phase_budget_is_anchored_at_test_phase_entry() {
    let framework = repo_text("kernel/src/test_framework/mod.rs");
    // Two separately named budgets, not one shared clock.
    assert!(framework
        .contains("pub const INITIALIZATION_WATCHDOG_BUDGET_MILLISECONDS: u64 = 20_000;"));
    assert!(framework
        .contains("pub const TEST_PHASE_LIVENESS_BUDGET_MILLISECONDS: u64 = 60_000;"));
    assert!(!framework.contains("PHASE_ONE_LIVENESS_BUDGET_MILLISECONDS"));
    for required in [
        "pub fn begin_initialization_watchdog(started_at: u64)",
        "pub fn initialization_watchdog_started_at() -> Option<u64>",
        "pub fn begin_test_phase_liveness_budget(started_at: u64)",
        "pub fn test_phase_liveness_started_at() -> Option<u64>",
    ] {
        assert!(framework.contains(required), "missing budget API: {required}");
    }
    // The test-phase anchor is published at test-phase entry, inside
    // run_all_tests; the kernel entry path in main_aarch64.rs must not
    // publish or read it.
    // claim-lint:ok: #522 C5; the mutation transcript is
    // planning/green-program/tracing/serials/522-c5-fixpass/mutation-kernel-entry-anchor-red.txt.
    let executor = repo_text("kernel/src/test_framework/executor.rs");
    let run_all_tests = function_body(&executor, "run_all_tests");
    assert!(run_all_tests.contains("super::begin_test_phase_liveness_budget("));
    let main = repo_text("kernel/src/main_aarch64.rs");
    assert!(main.contains("kernel::test_framework::begin_initialization_watchdog("));
    assert!(!main.contains("begin_test_phase_liveness_budget"));
    assert!(!main.contains("test_phase_liveness_started_at"));
    // The bring-up watchdog reads only the initialization anchor.
    assert!(main.contains("kernel::test_framework::initialization_watchdog_started_at()"));
    assert!(!main.contains("PHASE_ONE_LIVENESS_BUDGET_MILLISECONDS"));

    // The exit-kick gate spends the test-phase budget rather than the
    // kernel-entry one, and its own local ceiling stays strictly below that
    // budget so a real whole-gate overrun is still classified as the gate
    // ceiling.
    // claim-lint:ok: #522 C5; read back in 3 of 3 boots in
    // planning/green-program/tracing/522-C5-2026-09-07.md.
    let provider = repo_text("kernel/src/tracing/providers/teardown.rs");
    assert!(provider.contains("crate::test_framework::test_phase_liveness_started_at()"));
    assert!(provider.contains("crate::test_framework::TEST_PHASE_LIVENESS_BUDGET_MILLISECONDS"));
    assert!(!provider.contains("phase_one_liveness_started_at"));
    assert!(!provider.contains("PHASE_ONE_LIVENESS_BUDGET_MILLISECONDS"));
    assert!(!provider.contains("initialization_watchdog_started_at"));
    assert!(provider.contains("const EXIT_KICK_GATE_CEILING_MILLISECONDS: u64 = 45_000;"));
    // The real headroom assertion (parsed from source, not two literals bound
    // in this test body) lives in
    // fix_pass_v6_headroom_ratchet_reads_real_values below.

    // The oracle fixture exists, keeps the real ceiling order, and carries the
    // control, treatment, and real-exhaustion legs.
    let oracle = function_body(&provider, "exit_kick_budget_anchor_isolation_test");
    for required in [
        "\"inherited_kernel_entry_anchor\"",
        "\"test_phase_entry_anchor\"",
        "\"gate_window_exhaustion\"",
        "burn_milliseconds(counter_frequency_hz, FIXTURE_PRE_TEST_DELAY_MILLISECONDS);",
    ] {
        assert!(oracle.contains(required), "missing C5 oracle leg: {required}");
    }
    let test_phase_position = oracle
        .find("FixtureCause::TestPhaseCeiling, None")
        .expect("oracle test-phase ceiling arm");
    let gate_position = oracle
        .find("FixtureCause::GateCeiling, None")
        .expect("oracle gate ceiling arm");
    let absolute_position = oracle
        .find("FixtureCause::AbsoluteCeiling, None")
        .expect("oracle absolute ceiling arm");
    let no_progress_position = oracle
        .find("FixtureCause::NoProgress, Some(FIXTURE_TARGET_NAME)")
        .expect("oracle no-progress arm");
    assert!(test_phase_position < gate_position);
    assert!(gate_position < absolute_position);
    assert!(absolute_position < no_progress_position);
}


/// #522 C5 fix pass, finding V-1: the initialization watchdog must never be
/// able to reach its deadline before the SMP bring-up wait's own local
/// absolute ceiling does. Round 1 published the watchdog at the SAME
/// magnitude as the local ceiling but anchored strictly earlier (kernel
/// entry vs. the wait's own `start`), which is definitionally tighter for any
/// nonzero gap between the two anchors -- real initialization work always
/// makes that gap nonzero, so the local ceiling's own diagnostic was
/// unreachable in every boot_tests boot. The fix computes the watchdog's real
/// ceiling dynamically as max(published floor, local ceiling + measured gap +
/// margin), which cannot undercut the local ceiling's own deadline. This test
/// pins that construction and that the false "not a tighter bound" / "no
/// sooner than before" claims are gone. claim-lint:ok: #522 C5 fix pass V-1;
/// this test's own body, below, is the resolving proof.
#[test]
fn fix_pass_v1_watchdog_not_tighter_than_local_ceiling() {
    let framework = repo_text("kernel/src/test_framework/mod.rs");
    assert!(
        !framework.contains("not a tighter bound"),
        "V-1: the false 'not a tighter bound' claim must not survive in mod.rs"
    );
    assert!(
        !framework.contains("no sooner than before"),
        "V-1: the false 'no sooner than before' claim must not survive in mod.rs"
    );

    let main = repo_text("kernel/src/main_aarch64.rs");
    assert!(
        !main.contains("can only shorten the local 40-second ceiling"),
        "V-1: the false 'can only shorten' claim must not survive in main_aarch64.rs"
    );
    // The dynamic ceiling formula: computed after `start`, using the real
    // measured gap between the kernel-entry anchor and this wait's own start,
    // and a fixed margin, taking the max against the published floor so it
    // can only be extended relative to the local ceiling's own window, not
    // shortened below it.
    for required in [
        "let initialization_watchdog_ceiling_ticks = {",
        "timer::elapsed_ticks(start, initialization_started_at)",
        "const INITIALIZATION_WATCHDOG_LOCAL_CEILING_MARGIN_SECONDS: u64 = 3;",
        "let gap_extended_ticks = absolute_ceiling_ticks",
        "let effective_ticks = published_floor_ticks.max(gap_extended_ticks);",
        "[smp] initialization_watchdog gap_ms=",
    ] {
        assert!(main.contains(required), "V-1: missing dynamic ceiling fragment: {required}");
    }
    // The formula's inputs are computed strictly after `start` is captured,
    // so the gap it measures is real rather than assumed negligible: the
    // ceiling binding must appear after `let start = timer::rdtsc();` in
    // source order.
    let start_offset = main
        .find("let start = timer::rdtsc();")
        .expect("bring-up wait's start capture");
    let ceiling_offset = main
        .find("let initialization_watchdog_ceiling_ticks = {")
        .expect("dynamic ceiling binding");
    assert!(
        start_offset < ceiling_offset,
        "V-1: the dynamic ceiling must be computed after `start`, not before it"
    );

    // The fired-message now reports the real computed ceiling, not the raw
    // published floor constant, so the diagnostic stays honest if the
    // dynamic formula ever extends past the floor.
    let fired_message = main
        .find("Timeout waiting for CPUs: initialization watchdog ceiling")
        .map(|at| &main[at..(at + 400).min(main.len())])
        .expect("initialization watchdog fired-message");
    assert!(
        fired_message.contains("initialization_watchdog_ceiling_ticks.saturating_mul(1_000)"),
        "V-1: the fired-message must report the computed ceiling, not the raw floor constant"
    );
    assert!(
        !fired_message.contains("kernel::test_framework::INITIALIZATION_WATCHDOG_BUDGET_MILLISECONDS"),
        "V-1: the fired-message must not print the raw published-floor constant as the reached ceiling"
    );
}

/// #522 C5 fix pass, finding V-3: the two sequential watchdogs' worst cases
/// must fit inside the strict harness's own hard timeout with real margin, so
/// a pathological boot reaches an attributed in-kernel verdict rather than
/// the harness's unattributed external `ended_by=hard_timeout` kill. Round 1
/// published a 40,000ms watchdog floor plus a 60,000ms test-phase budget --
/// 100,000ms, past the harness's 90,000ms timeout. This test reads both real
/// constants (and the local absolute ceiling they must not undercut) out of
/// source and asserts the sum leaves real headroom under the hard timeout.
#[test]
fn fix_pass_v3_watchdog_and_test_phase_budgets_fit_under_hard_timeout() {
    let framework = repo_text("kernel/src/test_framework/mod.rs");
    let init_watchdog_floor_ms =
        parse_u64_const(&framework, "INITIALIZATION_WATCHDOG_BUDGET_MILLISECONDS");
    let test_phase_budget_ms =
        parse_u64_const(&framework, "TEST_PHASE_LIVENESS_BUDGET_MILLISECONDS");

    let provider = repo_text("kernel/src/tracing/providers/teardown.rs");
    let gate_ceiling_ms = parse_u64_const(&provider, "EXIT_KICK_GATE_CEILING_MILLISECONDS");
    // Headroom, not merely ordering: the gate is entered part-way into the
    // test phase, so the budget must still cover the whole gate ceiling from
    // there. Measured distance from test-phase entry to gate entry is about
    // 2.4-2.7s.
    assert!(
        gate_ceiling_ms + 10_000 <= test_phase_budget_ms,
        "V-3/V-6: test-phase budget {test_phase_budget_ms}ms leaves too little \
         headroom over the {gate_ceiling_ms}ms gate ceiling"
    );

    // The strict harness's own hard kill: docker/qemu/run-aarch64-boot-test-strict.sh
    // sets `timeout "${{BREENIX_STRICT_TIMEOUT_SECONDS:-90}}"`.
    let strict_script = repo_text("docker/qemu/run-aarch64-boot-test-strict.sh");
    assert!(strict_script.contains(r#"timeout "${BREENIX_STRICT_TIMEOUT_SECONDS:-90}""#));
    const STRICT_HARNESS_HARD_TIMEOUT_MILLISECONDS: u64 = 90_000;

    let summed_ms = init_watchdog_floor_ms.saturating_add(test_phase_budget_ms);
    assert!(
        summed_ms < STRICT_HARNESS_HARD_TIMEOUT_MILLISECONDS,
        "V-3: watchdog floor {init_watchdog_floor_ms}ms + test-phase budget \
         {test_phase_budget_ms}ms = {summed_ms}ms must stay under the \
         {STRICT_HARNESS_HARD_TIMEOUT_MILLISECONDS}ms hard timeout"
    );
    // Real margin, not a bare inequality: at least five seconds of headroom
    // under the hard timeout for the rest of boot and script overhead, on top
    // of whatever the dynamic watchdog formula in main_aarch64.rs adds beyond
    // this published floor for a boot's actual measured gap.
    assert!(
        summed_ms + 5_000 <= STRICT_HARNESS_HARD_TIMEOUT_MILLISECONDS,
        "V-3: only {}ms of headroom under the hard timeout; want at least 5000ms",
        STRICT_HARNESS_HARD_TIMEOUT_MILLISECONDS.saturating_sub(summed_ms)
    );

    // The local absolute ceiling the watchdog floor must not undercut (V-1):
    // the floor should already clear local_ceiling + margin for a negligible
    // gap, so the dynamic formula in main_aarch64.rs only needs to extend it
    // for a real, nonzero measured gap rather than as a matter of course.
    let main = repo_text("kernel/src/main_aarch64.rs");
    assert!(main.contains("const SMP_ONLINE_ABSOLUTE_CEILING_SECONDS: u64 = 15;"));
    assert!(main.contains("const SMP_ONLINE_NO_PROGRESS_WINDOW_SECONDS: u64 = 10;"));
    assert!(main.contains("const INITIALIZATION_WATCHDOG_LOCAL_CEILING_MARGIN_SECONDS: u64 = 3;"));
    let local_ceiling_ms = parse_u64_const(&main, "SMP_ONLINE_ABSOLUTE_CEILING_SECONDS") * 1_000;
    let margin_ms =
        parse_u64_const(&main, "INITIALIZATION_WATCHDOG_LOCAL_CEILING_MARGIN_SECONDS") * 1_000;
    assert!(
        local_ceiling_ms + margin_ms <= init_watchdog_floor_ms,
        "V-1: watchdog floor {init_watchdog_floor_ms}ms should already clear \
         local ceiling {local_ceiling_ms}ms + margin {margin_ms}ms for a \
         near-zero measured gap"
    );
}

/// #522 C5 fix pass, finding V-6: the ratchet's headroom assertion must read
/// the real source constants rather than comparing two `u64` literals bound
/// directly in the test body (which cannot redden for any source change).
/// This test's own existence and its use of `parse_u64_const` closes the
/// finding; `parse_u64_const_reads_real_values` above additionally proves the
/// parser reads what it claims to.
#[test]
fn fix_pass_v6_headroom_ratchet_reads_real_values() {
    let provider = repo_text("kernel/src/tracing/providers/teardown.rs");
    let gate_ceiling_ms = parse_u64_const(&provider, "EXIT_KICK_GATE_CEILING_MILLISECONDS");
    assert_eq!(gate_ceiling_ms, 45_000, "sanity: gate ceiling parses to its known value");

    let framework = repo_text("kernel/src/test_framework/mod.rs");
    let test_phase_budget_ms =
        parse_u64_const(&framework, "TEST_PHASE_LIVENESS_BUDGET_MILLISECONDS");
    assert!(gate_ceiling_ms + 10_000 <= test_phase_budget_ms);

    // The old ratchet's own vacuous form must not have simply moved rather
    // than been fixed: the test it used to live in (which still separately
    // pins the real budget API and oracle shape) must no longer bind two bare
    // `u64` literals to perform this headroom comparison itself.
    let this_file = repo_text("tests/teardown_structure.rs");
    let anchoring_test =
        function_body(&this_file, "test_phase_budget_is_anchored_at_test_phase_entry");
    assert!(
        !anchoring_test.contains("let gate_ceiling_milliseconds = 45_000u64;"),
        "V-6: the vacuous literal-comparison form must be gone, not duplicated"
    );
}

/// #522 C5 fix pass, finding V-8: `exit_kick_worker_window_isolation_test` is
/// a second, deeper consumer of the same test_phase_liveness budget the real
/// exit_kick_gate spends (about 39s of scenario ceilings versus the real
/// gate's 2-3s), but only the real gate reported its budget_anchor age on
/// entry. This test pins that the worker-isolation test now reports its own
/// anchor age too, so the round doc's "visible in every boot" claim is true
/// for every consumer of the budget, not only the shallowest one.
/// claim-lint:ok: #522 C5 fix pass V-8; this test's own body, below, is the
/// resolving proof.
#[test]
fn fix_pass_v8_worker_isolation_reports_budget_anchor_age() {
    let provider = repo_text("kernel/src/tracing/providers/teardown.rs");
    assert!(provider.contains(
        "\"[exit_kick_worker_isolation] budget_anchor=test_phase anchor_age_at_entry_ms={} budget_ms={} scenario_ceiling_ms={}\","
    ));
    // The real gate's own breadcrumb, for symmetry -- both consumers now
    // report their budget_anchor age on entry.
    assert!(provider.contains(
        "\"[exit_kick_gate] budget_anchor=test_phase anchor_age_at_gate_entry_ms={} budget_ms={} gate_ceiling_ms={}\","
    ));
    // The breadcrumb is bound to the worker-isolation test's own function
    // body, positioned after it obtains the test-phase anchor and before its
    // scenario loop begins spending the budget.
    let worker_isolation = function_body(&provider, "exit_kick_worker_window_isolation_test");
    let anchor_offset = worker_isolation
        .find("let Some(test_phase_started_at) = crate::test_framework::test_phase_liveness_started_at()")
        .expect("test-phase anchor binding");
    let breadcrumb_offset = worker_isolation
        .find("[exit_kick_worker_isolation] budget_anchor=test_phase")
        .expect("budget_anchor breadcrumb");
    let scenario_loop_offset = worker_isolation
        .find("for (scenario, frozen, union) in [")
        .expect("scenario loop");
    assert!(anchor_offset < breadcrumb_offset);
    assert!(breadcrumb_offset < scenario_loop_offset);
}


/// Issue 947: read the windows actually used by both boot fixtures.
#[test]
fn exit_kick_fixture_summed_budget_under_ten_seconds() {
    let provider = repo_text("kernel/src/tracing/providers/teardown.rs");
    let worker = function_body(&provider, "exit_kick_worker_window_isolation_test");
    let anchor = function_body(&provider, "exit_kick_budget_anchor_isolation_test");
    let w = |name| parse_u64_const(worker, name);
    let a = |name| parse_u64_const(anchor, name);
    let first = w("FIRST_PROGRESS_WINDOW_MILLISECONDS");
    let quiet = w("NO_PROGRESS_WINDOW_MILLISECONDS");
    let absolute = w("ABSOLUTE_WAIT_CEILING_MILLISECONDS");
    let delay = a("FIXTURE_PRE_TEST_DELAY_MILLISECONDS");
    let enclosing = a("FIXTURE_TEST_PHASE_BUDGET_MILLISECONDS");
    let gate = a("FIXTURE_GATE_CEILING_MILLISECONDS");
    let anchor_absolute = a("FIXTURE_ABSOLUTE_WAIT_CEILING_MILLISECONDS");
    let anchor_first = a("FIXTURE_FIRST_PROGRESS_WINDOW_MILLISECONDS");
    let anchor_quiet = a("FIXTURE_NO_PROGRESS_WINDOW_MILLISECONDS");
    // One union control, three frozen workers, then C5's pre-delay, immediate
    // inherited-anchor control, frozen treatment and advancing exhaustion.
    // Include the healthy rendezvous allowance and progress-window slop;
    // runtime breadcrumbs separately measure the total fixture elapsed time.
    let summed_budget = absolute + 3 * (first + quiet) + first / 2
        + delay + anchor_first + anchor_quiet + gate;
    assert!(summed_budget < 10_000,
        "per-boot fixture budget {summed_budget}ms must stay below 10000ms");
    assert!(quiet < first && first < absolute);
    assert!(absolute < w("GATE_CEILING_MILLISECONDS"));
    assert!(anchor_quiet < anchor_first && anchor_first < gate);
    assert!(gate < anchor_absolute && gate < enclosing && enclosing < delay);
}

/// Issue 947: pin five C4 and three C5 scenario entries.
#[test]
fn exit_kick_scaled_fixture_legs_remain_present() {
    let provider = repo_text("kernel/src/tracing/providers/teardown.rs");
    let worker = function_body(&provider, "exit_kick_worker_window_isolation_test");
    for leg in [
        "(\"before_union_worker_1\", Some(0usize), true)",
        "(\"after_worker_1\", Some(0), false)",
        "(\"after_worker_2\", Some(1), false)",
        "(\"after_worker_3\", Some(2), false)",
        "(\"after_healthy\", None, false)",
    ] {
        assert!(worker.contains(leg), "missing C4 leg: {leg}");
    }
    let anchor = function_body(&provider, "exit_kick_budget_anchor_isolation_test");
    for leg in [
        "(\"inherited_kernel_entry_anchor\", \"inherited\", true, false)",
        "(\"test_phase_entry_anchor\", \"test_phase\", false, false)",
        "(\"gate_window_exhaustion\", \"test_phase\", false, true)",
    ] {
        assert!(anchor.contains(leg), "missing C5 leg: {leg}");
    }
}

#[test]
fn console_cursor_state_is_not_scheduler_thread_state() {
    let sources = rust_sources_below("kernel/src");
    let fixture = with_synthetic_source(&sources, "kernel/src/synthetic_console_state.rs",
        "struct State { row: usize } struct Grid { state: State, main: State } \
         impl Grid { fn alternate_screen(&mut self) { self.state = self.main; } \
         fn reset(&mut self) { self.state = State { row: 0 }; } }");
    validate_opaque_thread_state_stores(&fixture)
        .expect("the console cursor fixture must preserve the opaque thread-state census");
}

#[test]
fn nested_state_fields_resolve_the_written_type_and_fail_closed() {
    for (field_type, expected) in [("u32", 0), ("Option<ThreadState>", 0), ("ThreadState", 1), ("Missing", 1)] {
        let fixture = format!(
            "struct Identity {{ state: {field_type} }} \
             struct Report {{ identity: Identity }} \
             struct Session {{ report: Report }} \
             impl Session {{ fn execute(&mut self) {{ self.report.identity.state = read_register(); }} }}"
        );
        assert_eq!(opaque_thread_state_store_offsets(&fixture, &code_mask(&fixture)).len(), expected,
            "field type {field_type}");
    }
    let opaque = "fn change(receiver: Unknown) { receiver.state = snapshot; }";
    assert_eq!(opaque_thread_state_store_offsets(opaque, &code_mask(opaque)).len(), 1);
}

/// DEV-324(3): exit-time retirement on a root another CPU bound waits for the
/// receipt's own epoch fence on exactly those CPUs before any other leg, and
/// reads the bound masks again after the row leg, so a CPU the fence did not
/// cover sends the receipt to the queue.
#[test]
fn exit_retirement_fences_the_other_cpus_that_bound_a_root() {
    let task = repo_text("kernel/src/task/process_task.rs");
    let proof = function_body(&task, "exit_root_proof");
    let position = |needle: &str| proof.find(needle).unwrap_or_else(|| panic!("exit_root_proof lost {needle}"));
    let fence = position("await_fence_on(&self.after_epoch, others, origin)");
    assert!(position("matches!(origin, RetireOrigin::Exit)") < fence, "an exit bound elsewhere must queue without waiting");
    assert!(fence < position("local_hardware_root()"), "fence after the register leg");
    assert!(position("self.live_row_names_root()") < proof.rfind("self.cpus_bound_besides(cpu)?").unwrap());
    assert_eq!(proof.matches("self.cpus_bound_besides(cpu)?").count(), 2);
    let wait = function_body(&task, "await_fence_on");
    assert!(wait.contains("snapshot.short_of_on(fence, cpus)") && wait.contains("EXIT_FENCE_WAIT_NS"));
    let scheduler = repo_text("kernel/src/task/scheduler.rs");
    assert!(function_body(&scheduler, "short_of_on").contains("retire_fence::short_of("));
}

/// DEV-338(2)c: x86-64 retires an exiting or exec'ing thread's address space
/// in its own system call. Without the epoch fence, the check holds only
/// when this CPU has left the roots first, only for a space no other row
/// ran on, and only when each other CPU still on a root is moved off it
/// after the shadow, cached-root and live-row legs find no way to load it
/// again. Each order below is one of those conditions.
#[test]
fn x86_own_retirement_leaves_the_root_and_refuses_a_shared_space() {
    let task = repo_text("kernel/src/task/process_task.rs");
    let proof = function_body(&task, "own_root_proof");
    let position = |needle: &str| proof.find(needle).unwrap_or_else(|| panic!("own_root_proof lost {needle}"));
    let shared = position("space_was_shared()");
    let register = position("local_hardware_root()");
    let shadow = position("shadow_root_is_live(self, online)");
    let forget = position("scheduler::forget_retiring_root(thread_id");
    let row = position("self.live_row_names_root()");
    let release = position("release_root_on_other_cpus(");
    assert!(shared < register && register < shadow, "a shared space queues before any leg");
    assert!(shadow < forget && forget < row && row < release, "release only once nothing can load a root again");
    assert!(proof.rfind("shadow_root_is_live(self, online)").unwrap() > release, "shadows retaken after the release");
    let retire = function_body(&task, "retire_now_or_queue");
    assert!(retire.contains("reclaim.own_root_proof(thread_id)"));
    let exit = function_body(&task, "thread_exit");
    let kernel_root = exit.find("load_kernel_root(").expect("x86 exit leaves its root");
    assert!(kernel_root < exit.find("retire_own_space(thread_id)").unwrap(), "the root is left before the proof");
    let handlers = repo_text("kernel/src/syscall/handlers.rs");
    assert!(function_body(&handlers, "sys_exit").contains("end_thread(exit_code & 0xff)"));
    assert!(function_body(&handlers, "end_thread").contains("ProcessScheduler::handle_own_exit("));
    let exec = function_body(&handlers, "sys_execv_with_frame");
    assert_eq!(exec.matches("install_exec_root(new_cr3)").count(), 2, "both exec arms load the new root");
    assert_eq!(exec.matches("set_next_cr3(new_cr3)").count(), 0, "no arm leaves the old root in CR3");
    assert_eq!(exec.matches("retire_superseded_roots(superseded_roots.take()").count(), 2);
    let install = function_body(&handlers, "install_exec_root");
    assert!(install.find("note_root_load(new_cr3)").unwrap() < install.find("Cr3::write(").unwrap());
    let space = repo_text("kernel/src/memory/address_space.rs");
    assert!(function_body(&space, "retire_tables").contains("note_space_shared(self.ever_shared())"));
}

/// docs/UNSAFE.md: every use of `unsafe` in the frame allocator names claims
/// that are there, and every claim names functions, tests, proofs, and callers
/// that are there.
#[test]
fn every_unsafe_use_of_the_frame_allocator_names_its_claims() {
    let read = |path: &str| fs::read_to_string(repo_root().join(path)).ok();
    let faults = unsafe_claims::faults(rust_sources_below("kernel/src"), &repo_text("docs/UNSAFE.md"), read);
    assert!(faults.is_empty(), "docs/UNSAFE.md and the code disagree:\n{}", faults.join("\n"));
}

/// Each kind of gap that the check above is for, made in a copy.
#[test]
fn the_unsafe_claims_check_finds_each_kind_of_gap() {
    let kernel = rust_sources_below("kernel/src");
    let doc = repo_text("docs/UNSAFE.md");
    let read = |path: &str| fs::read_to_string(repo_root().join(path)).ok();
    let change = |text: &str, from: &str, to: &str| {
        assert!(text.contains(from), "the text to change is gone: {from}");
        text.replacen(from, to, 1)
    };
    let meta = "kernel/src/memory/frame_meta.rs";
    for (path, from, to, fault) in [
        (meta, "// SAFETY: [A1 A2 I1 I10] a carved", "// a carved", "no SAFETY comment with tags"),
        (meta, "// SAFETY: [A1 A2 I1 I10] a carved", "// SAFETY: [A1 A2 I1 I99] a carved", "I99 is not a claim"),
        (meta, "// SAFETY: [A1 A2 I1 I10] a carved", "// SAFETY: [caller] a carved", "[caller] outside an unsafe fn"),
        (meta, "fn split_block(", "fn cut_block(", "I3: split_block is gone"),
        (meta, "fn filled<", "/// One.\nunsafe fn one() {}\nfn filled<", "no # Safety section"),
        ("kernel/src/memory/kva.rs", "deallocate_", "discard_", "I5: memory/kva.rs is a breaker, and no caller"),
        ("kernel/src/memory/tlb.rs", "\nuse ", "\nfn one() { deallocate_frame(FRAME) }\nuse ", "I5: memory/tlb.rs is a caller, and not among the breakers"),
        ("kernel/src/platform_config.rs", "// SAFETY: [A2] `probe`", "// `probe`", "no SAFETY comment with tags"),
    ] {
        let changed = with_replaced_source(kernel, path, change(source(kernel, path), from, to));
        let faults = unsafe_claims::faults(&changed, &doc, read);
        assert!(faults.iter().any(|found| found.contains(fault)), "{path}: {fault} was not found, but {faults:?}");
    }
    for (from, to, fault) in [
        ("on.aarch64 = { from = \"UEFI", "on.riscv64 = { from = \"UEFI", "A1: no answer for aarch64"),
        ("proved: Kani a_carve", "proved: Kani a_curve", "I1: no such backing"),
        ("::every_short_sequence", "::every_long_sequence", "I2: no such backing"),
        ("rests = [\"A4\"]\n", "", "A4: nothing rests on it"),
        ("rests = [\"A4\"]", "rests = [\"I4\"]", "I4 rests on itself"),
        ("[A3]\n", "[A2]\n", "a number twice"),
    ] {
        let faults = unsafe_claims::faults(kernel, &change(&doc, from, to), read);
        assert!(faults.iter().any(|found| found.contains(fault)), "{fault} was not found, but {faults:?}");
    }
}
