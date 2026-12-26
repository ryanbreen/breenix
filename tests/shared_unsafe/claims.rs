//! The bookkeeping of docs/UNSAFE.md: each use of `unsafe` in the frame
//! allocator names its claims, and each claim names places that exist. It
//! says nothing about whether a claim is true.
use super::{identifier_offsets, raw_code_mask};
use std::collections::{BTreeMap, BTreeSet};

/// The files whose every use is covered.
const FILES: [&str; 11] = [
    "kernel/src/memory/boot_ranges.rs",
    "kernel/src/memory/boot_ranges_arm64.rs",
    "kernel/src/memory/buddy.rs",
    "kernel/src/memory/dma.rs",
    "kernel/src/memory/frame_allocator.rs",
    "kernel/src/memory/frame_allocator_tests.rs",
    "kernel/src/memory/frame_meta.rs",
    "kernel/src/memory/frame_tally.rs",
    "kernel/src/memory/frame_tally_core.rs",
    "kernel/src/memory/page_cache_cpu.rs",
    "kernel/src/memory/zone.rs",
];
/// In this file, only these three.
const PLATFORM: &str = "kernel/src/platform_config.rs";
const PLATFORM_PARTS: [&str; 3] =
    ["impl LiveBootMemory {", "unsafe impl RangeStorage for LiveBootMemory {", "unsafe impl BootMemory for LiveBootMemory {"];
const PROCESSORS: [&str; 2] = ["x86_64", "aarch64"];

/// `source` with comments and strings blank, at the same offsets.
fn code(source: &str) -> String {
    let mask = raw_code_mask(source);
    let bytes = source.bytes().zip(mask).map(|(byte, code)| if code && byte.is_ascii() || byte == b'\n' { byte } else { b' ' });
    String::from_utf8(bytes.collect()).unwrap()
}

/// The offset after the block that opens at or after `at`.
fn block_end(code: &str, at: usize) -> usize {
    let open = at + code[at..].find('{').expect("a block opens");
    let mut depth = 0;
    for (offset, byte) in code.bytes().enumerate().skip(open) {
        depth += i32::from(byte == b'{') - i32::from(byte == b'}');
        if depth == 0 {
            return offset + 1;
        }
    }
    panic!("a block never closes");
}

/// The comment lines (`mark`: `//` or `///`) that belong to the item or the
/// statement around `at`, without the mark: between them and `at` stand only
/// attributes and the beginning of the same statement.
fn comment_above(source: &str, code: &str, at: usize, mark: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut end = source[..at].rfind('\n').unwrap_or(0);
    loop {
        let start = source[..end].rfind('\n').map_or(0, |at| at + 1);
        let line = source[start..end].trim();
        if line.starts_with(mark) {
            lines.push(line[mark.len()..].trim().to_owned());
        } else if !lines.is_empty() || line.is_empty() || code[start..end].contains([';', '{', '}']) {
            break;
        }
        if start == 0 {
            break;
        }
        end = start - 1;
    }
    lines.reverse();
    lines
}

/// Each use in `source[from..to]`: a line for each fault, and the numbers used.
fn uses(path: &str, source: &str, from: usize, to: usize, used: &mut BTreeSet<String>, faults: &mut Vec<String>) {
    let code = code(source);
    let mask = raw_code_mask(source);
    let find = |word: &str| identifier_offsets(source, &mask, word).into_iter().filter(|at| (from..to).contains(at)).collect::<Vec<_>>();
    let after = |at: usize, word: &str| code[at + word.len()..].split_whitespace().next().unwrap_or("").to_owned();
    let (mut trait_impls, mut unsafe_fns) = (Vec::new(), Vec::new());
    let mut sites = Vec::new();
    for at in find("unsafe") {
        match after(at, "unsafe").as_str() {
            "impl" => {
                trait_impls.push(at..block_end(&code, at));
                sites.push(at);
            }
            "fn" | "trait" => unsafe_fns.push(at),
            _ => sites.push(at),
        }
    }
    sites.extend(find("extern").into_iter().filter(|&at| code[at + 6..].trim_start().starts_with('{')));
    let line = |at: usize| format!("{path}:{}", source[..at].matches('\n').count() + 1);
    for &at in &unsafe_fns {
        let in_trait = trait_impls.iter().any(|body| body.contains(&at));
        if !in_trait && !comment_above(source, &code, at, "///").iter().any(|line| line == "# Safety") {
            faults.push(format!("{}: no # Safety section", line(at)));
        }
    }
    for at in sites {
        let comment = comment_above(source, &code, at, "//");
        let Some(first) = comment.iter().position(|line| line.starts_with("SAFETY: [")) else {
            faults.push(format!("{}: no SAFETY comment with tags", line(at)));
            continue;
        };
        let (tags, words) = comment[first]["SAFETY: [".len()..].split_once(']').unwrap_or(("", ""));
        if words.trim().is_empty() || comment.len() - first > 3 {
            faults.push(format!("{}: a reason of one to three lines follows the tags", line(at)));
        }
        match tags {
            "local" => {}
            "caller" => {
                let inside = unsafe_fns.iter().any(|&outer| after(outer, "unsafe") == "fn" && outer < at && code[outer..].find(['{', ';']).is_some_and(|next| code[outer + next..].starts_with('{') && at < block_end(&code, outer)));
                if !inside {
                    faults.push(format!("{}: [caller] outside an unsafe fn", line(at)));
                }
            }
            _ if tags.is_empty() => faults.push(format!("{}: no tags", line(at))),
            _ => used.extend(tags.split(' ').map(str::to_owned)),
        }
    }
}

/// A value of the claims: a string, an array of strings, or a table.
#[derive(Clone, Debug)]
enum Value {
    Text(String),
    List(Vec<String>),
    Table(BTreeMap<String, Value>),
}

/// The part of TOML that the claims use.
struct Toml<'a>(&'a str);

impl Toml<'_> {
    fn eat(&mut self, token: &str) -> bool {
        self.0 = self.0.trim_start();
        let rest = self.0.strip_prefix(token);
        self.0 = rest.unwrap_or(self.0);
        rest.is_some()
    }

    fn until(&mut self, end: char) -> Result<String, String> {
        let near = || self.0.chars().take(40).collect::<String>();
        let (text, rest) = self.0.split_once(end).ok_or_else(|| format!("docs/UNSAFE.md: no {end:?} after {:?}", near()))?;
        self.0 = rest;
        Ok(text.trim().to_owned())
    }

    fn value(&mut self) -> Result<Value, String> {
        if self.eat("\"") {
            return self.until('"').map(Value::Text);
        }
        if self.eat("[") {
            let mut list = Vec::new();
            while !self.eat("]") {
                if !self.eat("\"") {
                    return Err("docs/UNSAFE.md: a list holds strings".to_owned());
                }
                list.push(self.until('"')?);
                self.eat(",");
            }
            return Ok(Value::List(list));
        }
        if self.eat("{") {
            let mut table = BTreeMap::new();
            while !self.eat("}") {
                let key = self.until('=')?;
                table.insert(key, self.value()?);
                self.eat(",");
            }
            return Ok(Value::Table(table));
        }
        Err(format!("docs/UNSAFE.md: no value at {:?}", self.0.lines().next()))
    }
}

type Claims = Vec<(String, BTreeMap<String, Value>)>;

fn claims(doc: &str) -> Result<Claims, String> {
    let block = doc.split_once("\n```toml\n").and_then(|(_, rest)| rest.split_once("\n```\n")).ok_or("docs/UNSAFE.md: no claims")?.0;
    let mut toml = Toml(block);
    let mut claims = Claims::new();
    while !toml.0.trim().is_empty() {
        if toml.eat("[") {
            claims.push((toml.until(']')?, BTreeMap::new()));
            continue;
        }
        let key = toml.until('=')?;
        let value = toml.value()?;
        let (number, fields) = claims.last_mut().ok_or("docs/UNSAFE.md: a field before the first claim")?;
        if fields.insert(key.clone(), value).is_some() {
            return Err(format!("{number}: {key} twice"));
        }
    }
    Ok(claims)
}

fn has_fn(source: &str, name: &str) -> bool {
    [format!("fn {name}("), format!("fn {name}<")].iter().any(|start| source.contains(start.as_str()))
}

/// Everything wrong with the bookkeeping. `kernel` is each kernel source, and
/// `read` gives any other file.
pub fn faults(kernel: &[(String, String)], doc: &str, read: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let mut faults = Vec::new();
    let source = |path: &str| kernel.iter().find(|(candidate, _)| candidate == path).map(|(_, source)| source.as_str());
    let mut used = BTreeSet::new();
    for path in FILES {
        match source(path) {
            Some(text) => uses(path, text, 0, text.len(), &mut used, &mut faults),
            None => faults.push(format!("{path} is gone")),
        }
    }
    for part in PLATFORM_PARTS {
        let text = source(PLATFORM).unwrap_or_default();
        match text.find(&format!("\n{part}")) {
            Some(at) => uses(PLATFORM, text, at, block_end(&code(text), at), &mut used, &mut faults),
            None => faults.push(format!("{PLATFORM}: {part} is gone")),
        }
    }

    let claims = match claims(doc) {
        Ok(claims) => claims,
        Err(fault) => return vec![fault],
    };
    let numbers: Vec<&str> = claims.iter().map(|(number, _)| number.as_str()).collect();
    let known: BTreeSet<&str> = numbers.iter().copied().collect();
    if known.len() != numbers.len() {
        faults.push("docs/UNSAFE.md: a number twice".to_owned());
    }
    let rests: BTreeMap<&str, Vec<String>> = claims
        .iter()
        .map(|(number, fields)| {
            (number.as_str(), match fields.get("rests") {
                Some(Value::List(rests)) => rests.clone(),
                _ => Vec::new(),
            })
        })
        .collect();
    for number in used.iter().chain(rests.values().flatten()) {
        if !known.contains(number.as_str()) {
            faults.push(format!("{number} is not a claim"));
        }
    }
    // A claim is in use when a use or a claim in use rests on it.
    let reached = |first: &[String]| {
        let (mut reached, mut next) = (BTreeSet::new(), first.to_vec());
        while let Some(number) = next.pop() {
            if reached.insert(number.clone()) {
                next.extend(rests.get(number.as_str()).into_iter().flatten().cloned());
            }
        }
        reached
    };
    let in_use = reached(&used.iter().cloned().collect::<Vec<_>>());
    for number in &numbers {
        if !in_use.contains(*number) {
            faults.push(format!("{number}: nothing rests on it"));
        }
        if reached(&rests[number]).contains(*number) {
            faults.push(format!("{number} rests on itself"));
        }
    }

    for (number, fields) in &claims {
        let text = |key: &str| match fields.get(key) {
            Some(Value::Text(text)) if !text.is_empty() => Some(text.as_str()),
            _ => None,
        };
        let list = |key: &str| match fields.get(key) {
            Some(Value::List(list)) if !list.is_empty() => Some(list.as_slice()),
            _ => None,
        };
        if text("say").is_none() {
            faults.push(format!("{number}: says nothing"));
        }
        let mut backed: Vec<&String> = Vec::new();
        if number.starts_with('A') {
            for processor in PROCESSORS {
                match fields.get(&format!("on.{processor}")) {
                    Some(Value::Table(on)) => match (on.get("from"), on.get("backed")) {
                        (Some(Value::Text(from)), Some(Value::List(list))) if !from.is_empty() && !list.is_empty() => backed.extend(list),
                        _ => faults.push(format!("{number}: {processor} needs a document and a backing")),
                    },
                    _ => faults.push(format!("{number}: no answer for {processor}")),
                }
            }
        } else {
            backed.extend(list("backed").into_iter().flatten());
            if backed.is_empty() {
                faults.push(format!("{number}: no backing"));
            }
            let breakers = list("breakers").unwrap_or_default();
            match text("owner") {
                None => faults.push(format!("{number}: no owner")),
                Some(owner) if owner.starts_with("callers of ") => {
                    let words: Vec<&str> = owner["callers of ".len()..].split(", ").collect();
                    let callers: BTreeSet<&str> = kernel
                        .iter()
                        .filter(|(_, source)| words.iter().any(|word| source.contains(word)))
                        .filter(|(_, source)| {
                            let mask = raw_code_mask(source);
                            words.iter().any(|word| !identifier_offsets(source, &mask, word).is_empty())
                        })
                        .map(|(path, _)| path.strip_prefix("kernel/src/").unwrap())
                        .collect();
                    let listed: BTreeSet<&str> = breakers.iter().map(String::as_str).collect();
                    faults.extend(callers.difference(&listed).map(|path| format!("{number}: {path} is a caller, and not among the breakers")));
                    faults.extend(listed.difference(&callers).map(|path| format!("{number}: {path} is a breaker, and no caller")));
                }
                Some(owner) => {
                    if list("state").is_none() || breakers.is_empty() {
                        faults.push(format!("{number}: no state, or no breakers"));
                    }
                    for breaker in breakers {
                        let (file, name) = breaker.split_once("::").unwrap_or((owner, breaker));
                        let found = ["kernel/src/memory/", "kernel/src/"].iter().find_map(|dir| source(&format!("{dir}{file}")));
                        if !found.is_some_and(|source| has_fn(source, name)) {
                            faults.push(format!("{number}: {breaker} is gone"));
                        }
                    }
                }
            }
        }
        for backing in backed {
            let found = if let Some(proof) = backing.strip_prefix("proved: Kani ") {
                proof.split_once(", ").is_some_and(|(name, _)| {
                    ["buddy", "meta", "ranges"].iter().any(|file| {
                        read(&format!("tools/frame-proofs/src/{file}.rs")).is_some_and(|source| has_fn(&source, name))
                    })
                })
            } else if let Some(test) = backing.strip_prefix("tested: ") {
                test.split_once(", ").and_then(|(test, _)| test.split_once("::")).is_some_and(|(file, name)| {
                    read(&format!("tools/kmem-host-tests/tests/{file}")).is_some_and(|source| has_fn(&source, name))
                })
            } else {
                backing == "argued" || backing.starts_with("argued: ")
            };
            if !found {
                faults.push(format!("{number}: no such backing: {backing}"));
            }
        }
    }
    faults
}
