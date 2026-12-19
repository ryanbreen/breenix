//! tsort(1) — order items by their dependencies.
#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::process::ExitCode;
const HELP: &str = r#"Usage: tsort [FILE]
Read pairs of words from FILE or standard input. Print each word once,
before its successors. A repeated word in a pair declares a single item.
Report loops on standard error and continue with the remaining edges.
  --help  Show usage    --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("tsort");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }

    if let Some(extra) = parsed.operands.get(1) {
        return diag.usage(format_args!("extra operand {}", bu_quote::locale(extra)), 1);
    }
    let path = parsed.operands.first().copied().unwrap_or(OsStr::new("-"));
    let mut data = Vec::new();
    if let Err(e) = bu_io::input(path).and_then(|mut f| f.read_to_end(&mut data)) {
        return diag.operand(path, bu_diag::file_error(&e));
    }
    let mut graph = BTreeMap::<&[u8], Node>::new();
    let mut words = data
        .split(u8::is_ascii_whitespace)
        .filter(|s| !s.is_empty());
    while let Some(a) = words.next() {
        let Some(b) = words.next() else {
            return diag.error(
                format_args!(
                    "{}: input contains an odd number of tokens",
                    bu_diag::input_name(path)
                ),
                1,
            );
        };
        graph.entry(a).or_default();
        if a != b {
            graph.entry(b).or_default().incoming += 1;
            graph.get_mut(a).unwrap().next.push(b);
        }
    }
    let mut ready: VecDeque<_> = graph
        .iter()
        .filter(|(_, n)| n.incoming == 0)
        .map(|(&k, _)| k)
        .collect();
    let mut failed = false;
    let result = bu_io::stdout(|out| {
        while !graph.is_empty() {
            while let Some(key) = ready.pop_front() {
                let node = graph.remove(key).unwrap();
                out.write_all(key)?;
                writeln!(out)?;
                for dst in node.next.into_iter().rev() {
                    let target = graph.get_mut(dst).unwrap();
                    target.incoming -= 1;
                    if target.incoming == 0 {
                        ready.push_back(dst);
                    }
                }
            }
            if graph.is_empty() {
                break;
            }
            failed = true;
            // Every remaining node has a predecessor. Following those links
            // must revisit a node, even if the first one is downstream of a loop.
            let mut pred = BTreeMap::new();
            for (&src, n) in &graph {
                for &dst in &n.next {
                    pred.entry(dst).or_insert(src);
                }
            }
            let mut key = *graph.keys().next().unwrap();
            let mut seen = BTreeMap::new();
            let mut chain = Vec::new();
            let start = loop {
                if let Some(pos) = seen.insert(key, chain.len()) {
                    break pos;
                }
                chain.push(key);
                key = pred[key];
            };
            diag.error(
                format_args!("{}: input contains a loop:", bu_diag::input_name(path)),
                1,
            );
            let mut err = std::io::stderr().lock();
            for word in std::iter::once(&key).chain(chain[start + 1..].iter().rev()) {
                err.write_all(b"tsort: ")?;
                err.write_all(word)?;
                writeln!(err)?;
            }
            let from = graph.get_mut(pred[key]).unwrap();
            let before = from.next.len();
            from.next.retain(|&dst| dst != key);
            let removed = before - from.next.len();
            let target = graph.get_mut(key).unwrap();
            target.incoming -= removed;
            if target.incoming == 0 {
                ready.push_back(key);
            }
        }
        Ok(())
    });
    diag.finish(result, failed.into())
}
use std::{
    collections::{BTreeMap, VecDeque},
    ffi::OsStr,
    io::{Read, Write},
};
#[derive(Default)]
struct Node<'a> {
    incoming: usize,
    next: Vec<&'a [u8]>,
}
