//! Blocking-adapter census: Pipe/FIFO, Unix writes, and Console/Tty reads.
//! This deliberately bounded Rust recognizer fails closed on an unknown result
//! route. It is a structural regression check, not a Rust type checker.
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    Token(String),
    Group(char, Vec<Node>),
}
impl Node {
    pub fn token(&self) -> &str {
        if let Self::Token(t) = self {
            t
        } else {
            ""
        }
    }
    pub fn group(&self, delimiter: char) -> Option<&[Node]> {
        match self {
            Self::Group(d, n) if *d == delimiter => Some(n),
            _ => None,
        }
    }
}
/// Erase comments and literal contents before balancing groups. Escapes, nested
/// block comments and raw strings cannot inject fake wake/error tokens.
pub fn lex(source: &str) -> Vec<Node> {
    fn scan(bytes: &[u8], at: &mut usize, end: u8) -> Vec<Node> {
        let mut out = Vec::new();
        while *at < bytes.len() {
            let c = bytes[*at];
            if c == end && end != 0 {
                *at += 1;
                return out;
            }
            if c.is_ascii_whitespace() {
                *at += 1;
                continue;
            }
            if bytes[*at..].starts_with(b"//") {
                while *at < bytes.len() && bytes[*at] != b'\n' {
                    *at += 1;
                }
                continue;
            }
            if bytes[*at..].starts_with(b"/*") {
                *at += 2;
                let mut depth = 1;
                while depth > 0 {
                    assert!(*at < bytes.len(), "unterminated comment");
                    if bytes[*at..].starts_with(b"/*") {
                        depth += 1;
                        *at += 2;
                    } else if bytes[*at..].starts_with(b"*/") {
                        depth -= 1;
                        *at += 2;
                    } else {
                        *at += 1;
                    }
                }
                continue;
            }
            let raw_start = if c == b'r' || (c == b'b' && bytes.get(*at + 1) == Some(&b'r')) {
                let mut p = *at + if c == b'b' { 2 } else { 1 };
                while bytes.get(p) == Some(&b'#') {
                    p += 1;
                }
                (bytes.get(p) == Some(&b'"')).then_some(p)
            } else {
                None
            };
            if let Some(quote) = raw_start {
                let hashes = quote - *at - if c == b'b' { 2 } else { 1 };
                *at = quote + 1;
                loop {
                    assert!(*at < bytes.len(), "unterminated raw string");
                    if bytes[*at] == b'"'
                        && bytes
                            .get(*at + 1..*at + 1 + hashes)
                            .is_some_and(|s| s.iter().all(|b| *b == b'#'))
                    {
                        *at += 1 + hashes;
                        break;
                    }
                    *at += 1;
                }
                out.push(Node::Token("LITERAL".into()));
                continue;
            }
            // A char literal's one character is 1 to 4 UTF-8 bytes ('a', '\u{FFFD}'
            // spelled literally); a lifetime ('a) has no closing quote after it.
            let char_width = match bytes.get(*at + 1) {
                Some(0xC0..=0xDF) => 2,
                Some(0xE0..=0xEF) => 3,
                Some(0xF0..=0xF7) => 4,
                _ => 1,
            };
            if c == b'"'
                || (c == b'\''
                    && (bytes.get(*at + 1 + char_width) == Some(&b'\'')
                        || bytes.get(*at + 1) == Some(&b'\\')))
            {
                *at += 1;
                loop {
                    assert!(*at < bytes.len(), "unterminated literal");
                    let q = bytes[*at];
                    *at += 1;
                    if q == b'\\' {
                        *at += 1;
                    } else if q == c {
                        break;
                    }
                }
                out.push(Node::Token("LITERAL".into()));
                continue;
            }
            if let Some(close) = match c {
                b'(' => Some(b')'),
                b'[' => Some(b']'),
                b'{' => Some(b'}'),
                _ => None,
            } {
                *at += 1;
                out.push(Node::Group(c as char, scan(bytes, at, close)));
                continue;
            }
            assert!(!b")] }".contains(&c) || c == b' ', "unbalanced group");
            let start = *at;
            if c.is_ascii_alphanumeric() || c == b'_' {
                *at += 1;
                while *at < bytes.len()
                    && (bytes[*at].is_ascii_alphanumeric() || bytes[*at] == b'_')
                {
                    *at += 1;
                }
            } else {
                *at += 1;
                if *at < bytes.len()
                    && [
                        b"::", b"=>", b"->", b"!=", b"==", b"<=", b">=", b"&&", b"||", b"+=",
                    ]
                    .iter()
                    .any(|p| &bytes[start..=*at] == *p)
                {
                    *at += 1;
                }
            }
            out.push(Node::Token(
                String::from_utf8(bytes[start..*at].to_vec()).unwrap(),
            ));
        }
        assert_eq!(end, 0, "unclosed group");
        out
    }
    scan(source.as_bytes(), &mut 0, 0)
}
pub fn compact(nodes: &[Node]) -> String {
    nodes
        .iter()
        .map(|n| match n {
            Node::Token(t) => t.clone(),
            Node::Group(c, body) => format!(
                "{}{}{}",
                c,
                compact(body),
                match c {
                    '(' => ')',
                    '[' => ']',
                    _ => '}',
                }
            ),
        })
        .collect()
}
pub fn contains(nodes: &[Node], needle: &str) -> bool {
    compact(nodes).contains(needle)
}
pub fn read(path: &str) -> String {
    std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap()
}
#[derive(Clone, Debug)]
pub struct Function {
    pub params: Vec<String>,
    pub bool_params: Vec<String>,
    pub body: Vec<Node>,
}
pub fn functions(nodes: &[Node]) -> BTreeMap<String, Function> {
    let mut out = BTreeMap::new();
    for (i, n) in nodes.iter().enumerate() {
        if n.token() == "fn" {
            let name = nodes[i + 1].token().to_owned();
            let args_at = (i + 2..nodes.len())
                .find(|j| nodes[*j].group('(').is_some())
                .unwrap();
            let params = nodes[args_at]
                .group('(')
                .unwrap()
                .split(|n| n.token() == ",")
                .filter_map(|p| {
                    p.iter()
                        .position(|n| n.token() == ":")
                        .map(|j| p[j - 1].token().to_owned())
                })
                .collect();
            let bool_params = nodes[args_at]
                .group('(')
                .unwrap()
                .split(|n| n.token() == ",")
                .filter(|p| contains(p, ":bool"))
                .filter_map(|p| {
                    p.iter()
                        .position(|n| n.token() == ":")
                        .map(|j| p[j - 1].token().to_owned())
                })
                .collect();
            if let Some(body) = nodes[args_at + 1..]
                .iter()
                .take_while(|n| n.token() != ";")
                .find_map(|n| n.group('{'))
            {
                out.insert(
                    name,
                    Function {
                        params,
                        bool_params,
                        body: body.to_vec(),
                    },
                );
            }
        }
        if let Node::Group(_, inner) = n {
            out.extend(functions(inner));
        }
    }
    out
}
pub fn function(source: &str, name: &str) -> Vec<Node> {
    functions(&lex(source))
        .remove(name)
        .unwrap_or_else(|| panic!("missing function {name}"))
        .body
}

/// Match arms are top-level token spans terminated by commas or a block body.
/// Pattern groups are already balanced, so struct patterns cannot swallow bodies.
pub fn match_arms(nodes: &[Node], enum_name: &str) -> Vec<(Vec<String>, Vec<Node>)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < nodes.len() {
        if nodes[i].token() == enum_name && nodes.get(i + 1).is_some_and(|n| n.token() == "::") {
            if let Some(arrow) = (i..nodes.len())
                .take_while(|j| nodes[*j].token() != ",")
                .find(|j| nodes[*j].token() == "=>")
            {
                let names = nodes[i..arrow]
                    .windows(3)
                    .filter(|w| w[0].token() == enum_name && w[1].token() == "::")
                    .map(|w| w[2].token().to_owned())
                    .collect();
                let end = if nodes.get(arrow + 1).and_then(|n| n.group('{')).is_some() {
                    arrow + 2
                } else {
                    (arrow + 1..nodes.len())
                        .find(|j| nodes[*j].token() == ",")
                        .unwrap_or(nodes.len())
                };
                out.push((names, nodes[arrow + 1..end].to_vec()));
                i = end;
                continue;
            }
        }
        if let Node::Group(_, body) = &nodes[i] {
            out.extend(match_arms(body, enum_name));
        }
        i += 1;
    }
    out
}

fn boolean(nodes: &[Node], bindings: &BTreeMap<String, bool>) -> Option<bool> {
    if nodes.len() == 1 {
        if let Some(inner) = nodes[0].group('(') {
            return boolean(inner, bindings);
        }
        return match nodes[0].token() {
            "true" => Some(true),
            "false" => Some(false),
            t => bindings.get(t).copied(),
        };
    }
    if nodes.first().is_some_and(|n| n.token() == "!") {
        return boolean(&nodes[1..], bindings).map(|b| !b);
    }
    if let Some(i) = nodes.iter().position(|n| n.token() == "&&") {
        let a = boolean(&nodes[..i], bindings);
        let b = boolean(&nodes[i + 1..], bindings);
        return if a == Some(false) || b == Some(false) {
            Some(false)
        } else if a == Some(true) && b == Some(true) {
            Some(true)
        } else {
            None
        };
    }
    if contains(nodes, "status_flags") && contains(nodes, "&") && contains(nodes, "O_NONBLOCK") {
        if contains(nodes, "!=0") {
            return Some(false);
        }
        if contains(nodes, "==0") {
            return Some(true);
        }
    }
    None
}

/// Explore both unknown branches; prune only a derived mode predicate. Follow
/// local helpers and bind positional boolean arguments to renamed parameters.
fn inspect(
    nodes: &[Node],
    mut bindings: BTreeMap<String, bool>,
    defs: &BTreeMap<String, Function>,
    stack: &mut BTreeSet<String>,
) -> Result<(), String> {
    let mut defs = defs.clone();
    let mut i = 0;
    while i < nodes.len() {
        let token = nodes[i].token();
        if token == "let" {
            if let Some(semi) = (i + 1..nodes.len()).find(|j| nodes[*j].token() == ";") {
                if let Some(eq) = (i + 1..semi).find(|j| nodes[*j].token() == "=") {
                    if let Some(name) = nodes[i + 1..eq]
                        .iter()
                        .find(|n| !["mut", ""].contains(&n.token()))
                    {
                        if let Some(value) = boolean(&nodes[eq + 1..semi], &bindings) {
                            bindings.insert(name.token().to_owned(), value);
                        }
                        // 9e1ff0b3 added a live revocation predicate to reads.
                        // Follow a local zero-argument closure just like a
                        // named helper, inspecting its result route.
                        if nodes.get(eq + 1).is_some_and(|n| n.token() == "||") {
                            if let Some(body) = nodes.get(eq + 2).and_then(|n| n.group('{')) {
                                defs.insert(name.token().to_owned(), Function {
                                    params: Vec::new(), bool_params: Vec::new(), body: body.to_vec(),
                                });
                            }
                        }
                    }
                }
            }
        }
        if token == "if" {
            if let Some(open) = (i + 1..nodes.len()).find(|j| nodes[*j].group('{').is_some()) {
                let test = boolean(&nodes[i + 1..open], &bindings);
                if test != Some(false) {
                    inspect(
                        nodes[open].group('{').unwrap(),
                        bindings.clone(),
                        &defs,
                        stack,
                    )?;
                }
                i = open + 1;
                if nodes.get(i).is_some_and(|n| n.token() == "else") {
                    i += 1;
                    if let Some(other) = nodes.get(i).and_then(|n| n.group('{')) {
                        if test != Some(true) {
                            inspect(other, bindings.clone(), &defs, stack)?;
                        }
                        i += 1;
                    } else {
                        return Err("unrecognized else route".into());
                    }
                }
                continue;
            }
        }
        if token == "EAGAIN" || token == "11" {
            return Err(format!("blocking route reaches {token}"));
        }
        if let Some(args) = nodes.get(i + 1).and_then(|n| n.group('(')) {
            if let Some(def) = defs.get(token) {
                if !stack.insert(token.to_owned()) {
                    return Err(format!("recursive/unrecognized route {token}"));
                }
                let mut call_bindings = BTreeMap::new();
                for (param, arg) in def.params.iter().zip(args.split(|n| n.token() == ",")) {
                    if let Some(value) = boolean(arg, &bindings) {
                        call_bindings.insert(param.clone(), value);
                    }
                }
                inspect(&def.body, call_bindings, &defs, stack)?;
                stack.remove(token);
            } else if i == 0 || nodes[i - 1].token() != "." {
                // External primitive calls have explicit ownership elsewhere.
                // Unknown free functions (including extracted errno helpers)
                // cannot silently become an unexamined result route.
                const LEAVES: &[&str] = &[
                    "Ok",
                    "Err",
                    "Some",
                    "None",
                    "drop",
                    "clone",
                    "current_thread_id",
                    "check_signals_for_restartable_wait",
                    // SIGPIPE publication returns unit, not a syscall result.
                    "raise_sigpipe",
                    "with_scheduler",
                    "with_current",
                    "yield_current",
                    "arch_halt_while_blocked",
                    "preemption_release",
                    "preemption_hold",
                    // E2.2: the sleep's level release and retake, owned by
                    // task::park (they return a token and unit, not a result).
                    "release_for_sleep",
                    "retake_after_sleep",
                    "from",
                    "min",
                    "read_or_prepare",
                    "writer",
                    "queue",
                    "state",
                    "peer_closed",
                    "copy",
                    "is_empty",
                    "wake_readers",
                    // Device result-route primitives: copying cannot return EAGAIN;
                    // device_read serves the non-Console/Tty fallback only.
                    "copy_to_user",
                    "read_user_bytes",
                    "device_read",
                    // The virtual terminals' read route: `Vt(_)` is the device
                    // pattern, and vt_input selects a terminal's queue.
                    "Vt",
                    "vt_input",
                    // The terminal that job control asks about, and its answer
                    // for a read: go on, EIO, or the stop signal's restart.
                    "console",
                    "vt",
                    "map",
                    "live",
                    "check",
                    // A wait for memory: the step's own answer, whose closure is
                    // examined here, or ENOMEM, or a signal's error.
                    "with_memory",
                    "before_another_look",
                ];
                let empty_vec = token == "new"
                    && args.is_empty()
                    && i >= 2
                    && nodes[i - 1].token() == "::"
                    && nodes[i - 2].token() == "Vec";
                if !empty_vec
                    && !LEAVES.contains(&token)
                    && !["let", "=", ",", "&", "|", "||", "return"].contains(&token)
                    && token
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                {
                    return Err(format!("unrecognized called route {token}"));
                }
            }
        }
        if let Node::Group(_, inner) = &nodes[i] {
            inspect(inner, bindings.clone(), &defs, stack)?;
        }
        i += 1;
    }
    Ok(())
}
fn audit_helper(source: &str, entry: &str) -> Result<(), String> {
    let defs = functions(&lex(source));
    let f = defs
        .get(entry)
        .ok_or_else(|| format!("missing route {entry}"))?;
    let bindings = f.bool_params.iter().map(|p| (p.clone(), false)).collect();
    inspect(&f.body, bindings, &defs, &mut BTreeSet::new())
}

/// Traverse the entire Device arm of a read, so errors before the adapter and
/// errors introduced while converting its result are subject to the same audit.
/// Local error helpers are followed; descriptor mode is derived by inspect from
/// the live status_flags snapshot instead of assumed from a variable name.
fn audit_console_route(handlers: &str, helper: &str) -> Result<(), String> {
    let body = function(handlers, "read_target");
    let arms = match_arms(&body, "FdKind");
    let devices: Vec<_> = arms
        .iter()
        .filter(|(names, _)| names.iter().any(|name| name == "Device"))
        .collect();
    if devices.len() != 1 {
        return Err("missing/ambiguous Device read result route".into());
    }
    let route = &devices[0].1;
    let console = match_arms(route, "DeviceType");
    for family in ["Console", "Tty"] {
        let selected: Vec<_> = console
            .iter()
            .filter(|(names, _)| names.iter().any(|name| name == family))
            .collect();
        if selected.len() != 1 || !contains(&selected[0].1, "blocking_io::read_console(") {
            return Err(format!("missing/ambiguous {family} adapter route"));
        }
    }
    let mut defs = functions(&lex(&read("kernel/src/tty/revoke.rs")));
    let scratch = read("kernel/src/syscall/regular_read.rs");
    let zeroed = functions(&lex(&scratch))
        .remove("zeroed")
        .expect("read scratch allocation");
    defs.insert("zeroed".into(), zeroed);
    defs.extend(functions(&lex(handlers)));
    defs.extend(functions(&lex(helper)));
    inspect(route, BTreeMap::new(), &defs, &mut BTreeSet::new())
}

#[test]
fn revocation_predicate_is_audited_without_hiding_error_routes() {
    let handlers = read("kernel/src/syscall/handlers.rs");
    let helper = read("kernel/src/syscall/blocking_io.rs");
    audit_console_route(&handlers, &helper).expect("revocation-aware read route");
    // The predicate is a boolean helper, not an opaque syscall-result leaf.
    // Supplying its definition must expose an injected EAGAIN or unknown call.
    for result in ["Err(EAGAIN)", "unrecognized_error()"] {
        let helper = format!("{helper}\nfn vt_revoked_since(number: usize, opened: u64) -> bool {{ {result} }}");
        let error = audit_console_route(&handlers, &helper).unwrap_err();
        assert!(error.contains("EAGAIN") || error.contains("unrecognized_error"), "{error}");
    }
}

#[test]
fn console_result_route_rejects_blocking_eagain_with_adapter_retained() {
    let handlers = read("kernel/src/syscall/handlers.rs");
    let helper = read("kernel/src/syscall/blocking_io.rs");
    audit_console_route(&handlers, &helper).expect("live Console/Tty route");
    let call = "super::blocking_io::read_console(&mut user_buf, is_nonblocking, &live)";
    assert_eq!(handlers.matches(call).count(), 1);
    for terminal in [
        "SyscallResult::Err(errno::EAGAIN as u64)",
        "SyscallResult::Err(11)",
        "extracted_error()",
        "unknown_error()",
    ] {
        let mutated = handlers.replace(
            call,
            &format!("if !is_nonblocking && !crate::ipc::stdin::has_data() {{ return {terminal}; }} {call}"),
        ) + " fn extracted_error() -> SyscallResult { SyscallResult::Err(errno::EAGAIN as u64) }";
        let error = audit_console_route(&mutated, &helper).unwrap_err();
        assert!(
            error.contains("EAGAIN") || error.contains("11") || error.contains("unknown_error"),
            "mutation rejected for unrelated reason: {error}"
        );
    }
    let converted = handlers.replace(
        "SyscallResult::Err((-e) as u64)",
        "SyscallResult::Err(errno::EAGAIN as u64)",
    );
    assert_ne!(converted, handlers);
    assert!(audit_console_route(&converted, &helper).is_err());
    let renamed = handlers.replace("is_nonblocking", "descriptor_mode");
    audit_console_route(&renamed, &helper).expect("mode rename stays recognized");
    let nonblocking = handlers.replace(
        call,
        &format!("if is_nonblocking {{ return SyscallResult::Err(errno::EAGAIN as u64); }} {call}"),
    );
    audit_console_route(&nonblocking, &helper).expect("nonblocking EAGAIN remains permitted");
}

#[test]
fn console_route_restricts_preempt_count_to_the_wait_predicate() {
    let handlers = read("kernel/src/syscall/handlers.rs");
    let helper = read("kernel/src/syscall/blocking_io.rs");
    audit_console_route(&handlers, &helper).expect("live prepared wait");

    let failure = "return Err(errno::ESRCH);";
    assert!(helper.contains(failure));
    let direct = helper.replacen(
        failure,
        "return Err(crate::per_cpu::context_count() as i32 + 10);",
        1,
    );
    // E2.2: the level the sleep releases is task::park's; preemption read at
    // that site still must not reach an errno.
    let bound = helper.replacen(
        "let released = crate::task::park::release_for_sleep();",
        "let released = crate::task::park::release_for_sleep();\n        return Err(crate::per_cpu::context_count() as i32 + 10);",
        1,
    );
    assert_ne!(bound, helper);
    for mutated in [direct, bound] {
        let error = audit_console_route(&handlers, &mutated).expect_err("preemption reaches errno");
        assert!(error.contains("context_count") || error.contains("release_preempt"), "{error}");
    }
}

#[test]
fn parser_tracks_renames_negation_formatting_and_extracted_errors() {
    let good = "fn renamed(nonblocking: bool) { let should_park = !nonblocking; if !should_park { return error_leaf(); } Ok(0) } fn error_leaf() { Err(EAGAIN) }";
    assert!(audit_helper(good, "renamed").is_ok());
    let extracted = "fn route(nonblocking: bool) { renamed( nonblocking ) } fn renamed(mode: bool) { if mode { Err(EAGAIN) } else { Ok(0) } }";
    assert!(audit_helper(extracted, "route").is_ok());
    assert!(audit_helper(&extracted.replace("if mode", "if !mode"), "route").is_err());
    assert!(audit_helper(
        "fn route(nonblocking: bool) { opaque_error_helper() }",
        "route"
    )
    .is_err());
    assert!(audit_helper(
        "fn route(nonblocking: bool) { hidden() } fn hidden() { Err(11) }",
        "route"
    )
    .is_err());
    assert!(audit_helper(
        "fn route(nonblocking: bool) { /* Err(EAGAIN) */ let text = \"Err(11)\"; Ok(0) }",
        "route"
    )
    .is_ok());
}

/// A char literal holding a multi-byte character (kernel/src/log_buffer.rs
/// pushes a literal U+FFFD) is one literal, and a lifetime stays a token.
#[test]
fn lexer_reads_multibyte_char_literals_and_keeps_lifetimes() {
    let nodes = lex("fn f<'a>(t: &'a str) { text.push('\u{FFFD}'); let c = '\u{1F600}'; }");
    let tokens = compact(&nodes);
    assert!(tokens.contains("text.push(LITERAL);letc=LITERAL;"), "{tokens}");
    assert!(tokens.contains("t:&'astr"), "{tokens}");
}

#[test]
fn repaired_families_have_no_blocking_eagain_exit() {
    let signals = read("kernel/src/syscall/signal.rs");
    assert!(signals.contains("pub(crate) fn raise_sigpipe() {"));
    let publish = function(&signals, "raise_sigpipe");
    assert!(contains(&publish, "signals.set_pending_info(SIGPIPE,info)"));
    assert!(!contains(&publish, "Err("));
    assert!(!contains(&publish, "EAGAIN"));
    let handlers = read("kernel/src/syscall/handlers.rs");
    let nodes = lex(&handlers);
    let compacted = compact(&nodes);
    let mut discovered = BTreeSet::new();
    for pair in nodes.windows(3) {
        if pair[0].token() == "FdKind" && pair[1].token() == "::" {
            discovered.insert(pair[2].token().to_owned());
        }
    }
    // FdKind lives inside function groups: walk the derived token tree.
    fn census(nodes: &[Node], set: &mut BTreeSet<String>) {
        for w in nodes.windows(3) {
            if w[0].token() == "FdKind" && w[1].token() == "::" {
                set.insert(w[2].token().to_owned());
            }
        }
        for node in nodes {
            if let Node::Group(_, inner) = node {
                census(inner, set);
            }
        }
    }
    census(&nodes, &mut discovered);
    for family in ["PipeWrite", "FifoWrite", "Socket", "Device"] {
        assert!(discovered.contains(family), "census lost {family}");
    }
    let helper = read("kernel/src/syscall/blocking_io.rs");
    let sockets = read("kernel/src/syscall/socket.rs");
    let unix = read("kernel/src/socket/unix.rs");
    // The socket write route: handlers.rs hands the descriptor mode to
    // socket_write, which carries it in SendMsg.nonblock across the protocol's
    // trait object; Unix gives that mode and its optional deadline to wait_until.
    let mut defs = functions(&lex(&helper));
    defs.insert(
        "socket_write".into(),
        functions(&lex(&sockets))
            .remove("socket_write")
            .expect("socket_write route"),
    );
    let roots: Vec<_> = defs
        .keys()
        .filter(|name| {
            !["read_console", "read_terminal"].contains(&name.as_str())
                && compacted.contains(&format!("blocking_io::{name}("))
        })
        .collect();
    assert_eq!(
        roots.len(),
        1,
        "pipe/FIFO must reach their recognized writer adapter"
    );
    assert_eq!(
        compacted
            .matches(&format!("blocking_io::{}(", roots[0]))
            .count(),
        1,
        "shared Pipe/Fifo match must delegate together"
    );
    let routes = match_arms(&nodes, "WriteOperation");
    for family in ["Pipe", "Fifo", "Socket"] {
        let arms: Vec<_> = routes
            .iter()
            .filter(|(names, _)| names.iter().any(|name| name == family))
            .collect();
        assert_eq!(arms.len(), 1, "missing/ambiguous {family} result route");
        let snapshot_family = if family == "Pipe" {
            "PipeWrite"
        } else if family == "Fifo" {
            "FifoWrite"
        } else {
            "Socket"
        };
        let snapshots = match_arms(&nodes, "FdKind");
        let snapshot = snapshots
            .iter()
            .find(|(names, _)| names.iter().any(|n| n == snapshot_family))
            .expect("snapshot arm discovered");
        fn mode_field(nodes: &[Node]) -> Option<String> {
            for node in nodes {
                if let Node::Group(_, body) = node {
                    for field in body.split(|n| n.token() == ",") {
                        if field.iter().any(|n| n.token() == ":")
                            && contains(field, "status_flags")
                            && contains(field, "&")
                            && contains(field, "O_NONBLOCK")
                            && contains(field, "!=0")
                        {
                            return Some(field[0].token().to_owned());
                        }
                    }
                    if let Some(found) = mode_field(body) {
                        return Some(found);
                    }
                }
            }
            None
        }
        let field = mode_field(&snapshot.1)
            .expect("mode field derived from status_flags & O_NONBLOCK != 0");
        fn pattern_binding(nodes: &[Node], family: &str, field: &str) -> Option<String> {
            for (i, node) in nodes.iter().enumerate() {
                if node.token() == "WriteOperation"
                    && nodes.get(i + 2).is_some_and(|n| n.token() == family)
                {
                    if let Some(pattern) = nodes.get(i + 3).and_then(|n| n.group('{')) {
                        for item in pattern.split(|n| n.token() == ",") {
                            if item.first().is_some_and(|n| n.token() == field) {
                                if item.len() == 1 {
                                    return Some(field.into());
                                }
                                if item.len() == 3
                                    && item[1].token() == ":"
                                    && !item[2].token().is_empty()
                                {
                                    return Some(item[2].token().into());
                                }
                            }
                        }
                    }
                }
                if let Node::Group(_, body) = node {
                    if let Some(binding) = pattern_binding(body, family, field) {
                        return Some(binding);
                    }
                }
            }
            None
        }
        let binding = pattern_binding(&nodes, family, &field)
            .expect("snapshotted mode destructured into adapter");
        let mut mode = BTreeMap::new();
        mode.insert(binding.clone(), false);
        if family == "Socket" {
            // The arm hands the mode to socket_write, whose result is the
            // send's, converted without adding an errno of its own.
            assert!(
                contains(&arms[0].1, "socket::socket_write("),
                "Socket write route no longer reaches socket_write"
            );
        } else {
            inspect(&arms[0].1, mode, &defs, &mut BTreeSet::new())
                .unwrap_or_else(|e| panic!("{family} adapter: {e}"));
        }
        assert!(
            contains(&arms[0].1, &format!(",{binding})")),
            "{family} lost owned handle or mode forwarding"
        );
    }
    audit_helper(&helper, roots[0])
        .unwrap_or_else(|e| panic!("Pipe/FIFO blocking route rejected: {e}"));
    assert!(
        socket_mode_reaches_unix_writer(&sockets, &unix),
        "socket_write's mode no longer reaches the socket wait"
    );
    assert!(
        unix_wait_contract(&unix, &read("kernel/src/socket/wait.rs")),
        "Unix send can expose full-queue EAGAIN outside nonblock or an expired deadline"
    );
    audit_helper(&helper, "read_console").expect("Console/Tty blocking route");
    audit_console_route(&handlers, &helper).expect("Console/Tty syscall result route");
    println!("Pipe/FIFO/Unix writes and Console/Tty reads: bounded blocking EAGAIN census");
}

/// Validate the actual shared wait boundary: EAGAIN is legal for nonblock
/// or an expired configured timeout. Full-queue Unix check results retry.
fn unix_wait_contract(unix: &str, wait: &str) -> bool {
    fn guarded(nodes: &[Node], allowed: bool) -> bool {
        let mut i = 0;
        while i < nodes.len() {
            if nodes[i].token() == "if" {
                if let Some(open) = (i + 1..nodes.len()).find(|j| nodes[*j].group('{').is_some()) {
                    let condition = compact(&nodes[i + 1..open]);
                    let permit = condition.split("||").all(|cause| {
                        cause == "nonblock"
                            || cause == "deadline_ns.is_some_and(|deadline|now_ns()>=deadline)"
                    });
                    if !guarded(nodes[open].group('{').unwrap(), allowed || permit) {
                        return false;
                    }
                    i = open + 1;
                    continue;
                }
            }
            if matches!(nodes[i].token(), "EAGAIN" | "11") && !allowed {
                return false;
            }
            if let Node::Group(_, inner) = &nodes[i] {
                if !guarded(inner, allowed) {
                    return false;
                }
            }
            i += 1;
        }
        true
    }
    let send = compact(&function(unix, "sendmsg"));
    let retry = send.split("Err((EAGAIN,message))=>{").nth(1).unwrap_or("");
    send.contains("letdeadline=sk.common.snd_deadline();")
        && send.contains("wait_until(sk,msg.nonblock,deadline,||")
        && !send.contains("Some(Err(EAGAIN))")
        && !send.contains("Some(Err(11))")
        && !send.contains("returnErr(EAGAIN)")
        && !send.contains("returnErr(11)")
        && retry.contains("None")
        && !retry.contains("Some(Err(EAGAIN))")
        && guarded(&function(wait, "wait_until"), false)
}

/// The descriptor mode crosses the protocol's trait object in SendMsg: write(2)
/// hands it to send_all, which sets SendMsg.nonblock from it for each piece,
/// send_once passes the message on whole, and the Unix adapter's sendmsg gives
/// msg.nonblock to the shared socket wait.
fn socket_mode_reaches_unix_writer(sockets: &str, unix: &str) -> bool {
    let signature =
        compact(&lex(sockets)).contains("fnsocket_write(sk:&Arc<Socket>,data:&[u8],nonblock:bool)");
    let write = compact(&function(sockets, "socket_write"));
    let all = compact(&function(sockets, "send_all"));
    let once = compact(&function(sockets, "send_once"));
    let adapter = compact(&function(unix, "sendmsg"));
    signature
        && write.contains("send_all(sk,data.len(),0,nonblock,")
        && all.contains("flags,nonblock,rights:")
        && all.contains("send_once(sk,&mutmsg)")
        && once.contains("sk.ops().sendmsg(sk,msg)")
        && adapter.contains("letdeadline=sk.common.snd_deadline();")
        && adapter.contains("wait_until(sk,msg.nonblock,deadline,||")
}

#[test]
fn socket_mode_route_rejects_a_dropped_mode() {
    let sockets = read("kernel/src/syscall/socket.rs");
    let unix = read("kernel/src/socket/unix.rs");
    assert!(socket_mode_reaches_unix_writer(&sockets, &unix));
    assert!(!socket_mode_reaches_unix_writer(
        &sockets,
        &unix.replace(
            "wait_until(sk, msg.nonblock, deadline",
            "wait_until(sk, false, deadline"
        )
    ));
    for (from, to) in [
        ("                nonblock,\n", "                nonblock: false,\n"),
        ("send_all(sk, data.len(), 0, nonblock,", "send_all(sk, data.len(), 0, false,"),
    ] {
        let dropped = sockets.replace(from, to);
        assert_ne!(dropped, sockets, "socket mode mutation did not apply");
        assert!(!socket_mode_reaches_unix_writer(&dropped, &unix));
    }
    let wait = read("kernel/src/socket/wait.rs");
    assert!(unix_wait_contract(&unix, &wait));
    let blocking = wait.replace("if nonblock ||", "if !nonblock ||");
    assert_ne!(blocking, wait, "wait mutation did not apply");
    assert!(!unix_wait_contract(&unix, &blocking));
}

#[test]
fn blocking_eagain_mutations_fail_the_live_helper_census() {
    let source = read("kernel/src/syscall/blocking_io.rs");
    audit_helper(&source, "write_pipe").unwrap();
    for terminal in [
        "return SyscallResult::Err(errno::EAGAIN as u64);",
        "return SyscallResult::Err(11);",
        "return hidden_error();",
    ] {
        let mutated = source.replace(
            "if is_nonblocking {",
            &format!("if !is_nonblocking {{ {terminal} }} if is_nonblocking {{"),
        );
        assert_ne!(mutated, source, "blocking mutation did not apply");
        assert!(
            audit_helper(&mutated, "write_pipe").is_err(),
            "{terminal} escaped census"
        );
    }
    let extracted = source.replace(
        "if is_nonblocking {",
        "if !is_nonblocking { return extracted_error(); } if is_nonblocking {",
    )
        + " fn extracted_error() -> SyscallResult { SyscallResult::Err(errno::EAGAIN as u64) }";
    assert!(audit_helper(&extracted, "write_pipe").is_err());
    let renamed = source
        .replace("write_pipe", "renamed_adapter")
        .replace("wait_prepared", "renamed_wait")
        .replace("progress_or_error", "renamed_result")
        .replace("is_nonblocking", "mode");
    audit_helper(&renamed, "renamed_adapter").expect("helper and mode rename remain recognized");
    let new_code = lex(&source);
    fn raw_errno(nodes: &[Node]) -> bool {
        nodes.iter().any(|n| match n {
            Node::Token(t) => t == "11" || t == "32",
            Node::Group(_, body) => raw_errno(body),
        })
    }
    assert!(
        !raw_errno(&new_code),
        "new syscall adapter must use named errnos in every mode"
    );
}
