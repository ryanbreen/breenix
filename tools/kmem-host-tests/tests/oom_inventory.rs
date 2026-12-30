//! E1-4: each runtime use of an infallible allocation API in kernel/src has
//! an owner in docs/plans/e1-oom-inventory.json (E1 plan, 7.4 and E1-11 to
//! E1-20).
//!
//! The scan parses each kernel source file with `syn` and records, per file
//! and function, the calls that allocate and abort on failure: the
//! constructors, methods and macros in `ALLOCATING_*` below. Code under
//! `#[cfg(test)]` or `#[test]` is outside the rule. Macro bodies are scanned
//! when they parse as a comma-separated expression list, which covers the
//! logging and assertion macros. A site is matched to an inventory row by its
//! file and function path (`Type::method`, `outer::inner`, `mod::function`),
//! or, for a row with a `site`, by that one call (`site_row_errors`).
//!
//! `BREENIX_OOM_INVENTORY_DUMP=<file>` writes the unowned sites as JSON, which
//! `scripts/kmem-oom-inventory-fill.py` turns into rows.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use proc_macro2::Span;
use libjson::Value;
use syn::spanned::Spanned;
use syn::visit::Visit;

/// `Type::function` calls that allocate infallibly.
const ALLOCATING_CALLS: &[(&str, &str)] = &[
    ("Box", "new"),
    ("Box", "pin"),
    ("Arc", "new"),
    ("Rc", "new"),
    ("String", "from"),
    ("String", "with_capacity"),
    ("Vec", "with_capacity"),
    ("VecDeque", "with_capacity"),
];

/// Methods of the `alloc` collections and conversions that allocate
/// infallibly. A same-named method of another type is reported as well; its
/// row says so when it is converted.
const ALLOCATING_METHODS: &[&str] = &[
    "push",
    "push_back",
    "push_front",
    "push_str",
    "insert",
    "extend",
    "extend_from_slice",
    "append",
    "resize",
    "reserve",
    "reserve_exact",
    "collect",
    "to_vec",
    "to_string",
    "to_owned",
    "into_boxed_slice",
];

/// Macros that allocate infallibly.
const ALLOCATING_MACROS: &[&str] = &["vec", "format"];

/// The owners a row may name: E1-4 for boot sites, a conversion PR, or `test`
/// for code built only with a test feature.
const OWNERS: &[&str] = &[
    "E1-4", "E1-11", "E1-12", "E1-13", "E1-14", "E1-14a", "E1-15", "E1-16", "E1-17", "E1-18",
    "E1-19", "E1-20", "test",
];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// Whether a `cfg` predicate can hold only in a test build.
fn requires_test(meta: &syn::Meta, boot_tests: bool) -> bool {
    match meta {
        syn::Meta::Path(path) => path.is_ident("test"),
        syn::Meta::List(list) => {
            let Ok(nested) = list.parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            ) else {
                return false;
            };
            if list.path.is_ident("all") {
                nested.iter().any(|meta| requires_test(meta, boot_tests))
            } else if list.path.is_ident("any") {
                !nested.is_empty() && nested.iter().all(|meta| requires_test(meta, boot_tests))
            } else {
                false
            }
        }
        syn::Meta::NameValue(value) => boot_tests && value.path.is_ident("feature")
            && matches!(&value.value, syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(name), .. })
                if name.value() == "boot_tests"),
    }
}

fn is_test_only(attrs: &[syn::Attribute], boot_tests: bool) -> bool {
    attrs.iter().any(|attr| {
        if attr.path().is_ident("test") {
            return true;
        }
        attr.path().is_ident("cfg")
            && attr.parse_args::<syn::Meta>().is_ok_and(|meta| requires_test(&meta, boot_tests))
    })
}

fn path_attr(attrs: &[syn::Attribute]) -> Option<String> {
    attrs.iter().find_map(|attr| match &attr.meta {
        syn::Meta::NameValue(nv) if nv.path.is_ident("path") => match &nv.value {
            syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(s), .. }) => Some(s.value()),
            _ => None,
        },
        _ => None,
    })
}

/// The file an out-of-line `mod name;` in `file` names.
fn module_file(file: &Path, name: &str, attrs: &[syn::Attribute]) -> Option<PathBuf> {
    let dir = file.parent()?;
    if let Some(path) = path_attr(attrs) {
        return Some(dir.join(path));
    }
    let stem = file.file_stem()?.to_str()?;
    let base = if matches!(stem, "mod" | "lib" | "main") { dir.to_path_buf() } else { dir.join(stem) };
    [base.join(format!("{name}.rs")), base.join(name).join("mod.rs")]
        .into_iter()
        .find(|candidate| candidate.is_file())
}

#[derive(Default)]
struct Scan {
    /// (file, function) -> one line where an allocating API appears.
    sites: BTreeMap<(String, String), usize>,
    /// Sites whose allocation cannot be backed by an earlier reservation.
    unconditional: BTreeMap<(String, String), usize>,
    /// The unconditional sites of each function: line and allocating API.
    unconditional_apis: BTreeMap<(String, String), Vec<(usize, String)>>,
    /// The sites of each function, conditional or not: line and API.
    all_apis: BTreeMap<(String, String), Vec<(usize, String)>>,
    /// The sites of each function as their call text, whitespace collapsed;
    /// a repeat of the same text in one function gets ` #2`, ` #3` and so on.
    /// A `site` row names one of these.
    calls: BTreeMap<(String, String), Vec<String>>,
    /// Out-of-line modules declared under `#[cfg(test)]`.
    test_modules: BTreeSet<PathBuf>,
    /// The out-of-line module declarations: (declaring file, declared file).
    children: Vec<(PathBuf, PathBuf)>,
}

struct Visitor<'a> {
    file: &'a Path,
    /// The file's source and the byte offset of each line's start.
    source: &'a str,
    lines: Vec<usize>,
    rel: String,
    scope: Vec<String>,
    in_fn: usize,
    test_depth: usize,
    exclude_boot_tests: bool,
    /// Whether the call that is visited next has a `?` after it.
    tried: bool,
    scan: &'a mut Scan,
}

impl Visitor<'_> {
    /// The source text from `start` to `end`, whitespace collapsed.
    fn text(&self, start: proc_macro2::LineColumn, end: proc_macro2::LineColumn) -> String {
        let offset = |at: proc_macro2::LineColumn| {
            let line = self.lines[at.line - 1];
            line + self.source[line..].chars().take(at.column).map(char::len_utf8).sum::<usize>()
        };
        self.source[offset(start)..offset(end)].split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Record the site at `line` whose call runs from `start` to `end`.
    fn record(&mut self, line: usize, (start, end): (Span, Span), unconditional: bool, api: &str) {
        if self.test_depth > 0 || self.in_fn == 0 {
            return;
        }
        let key = (self.rel.clone(), self.scope.join("::"));
        let call = self.text(start.start(), end.end());
        let calls = self.scan.calls.entry(key.clone()).or_default();
        let repeat = format!("{call} #");
        let repeats = calls.iter().filter(|c| **c == call || c.starts_with(&repeat)).count();
        calls.push(if repeats == 0 { call } else { format!("{call} #{}", repeats + 1) });
        if unconditional {
            self.scan.unconditional.entry(key.clone()).or_insert(line);
            self.scan.unconditional_apis.entry(key.clone()).or_default().push((line, api.to_string()));
        }
        self.scan.all_apis.entry(key.clone()).or_default().push((line, api.to_string()));
        self.scan.sites.entry(key).or_insert(line);
    }

    fn scoped(&mut self, name: String, is_fn: bool, test: bool, f: impl FnOnce(&mut Self)) {
        self.scope.push(name);
        self.in_fn += usize::from(is_fn);
        self.test_depth += usize::from(test);
        f(self);
        self.test_depth -= usize::from(test);
        self.in_fn -= usize::from(is_fn);
        self.scope.pop();
    }

    fn macro_body(&mut self, mac: &syn::Macro) {
        let name = mac.path.segments.last().map(|s| s.ident.to_string()).unwrap_or_default();
        if ALLOCATING_MACROS.contains(&name.as_str()) {
            let close = match &mac.delimiter {
                syn::MacroDelimiter::Paren(p) => p.span.close(),
                syn::MacroDelimiter::Brace(b) => b.span.close(),
                syn::MacroDelimiter::Bracket(b) => b.span.close(),
            };
            let extent = (mac.path.segments.first().unwrap().ident.span(), close);
            self.record(line_of(mac.path.segments.last().unwrap().ident.span()), extent, true, &name);
        }
        let parser = syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated;
        if let Ok(exprs) = mac.parse_body_with(parser) {
            for expr in &exprs {
                self.visit_expr(expr);
            }
        }
    }
}

fn line_of(span: proc_macro2::Span) -> usize {
    span.start().line
}

fn type_name(ty: &syn::Type) -> String {
    match ty {
        syn::Type::Path(path) => path
            .path
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .unwrap_or_else(|| "_".into()),
        syn::Type::Reference(reference) => type_name(&reference.elem),
        _ => "_".into(),
    }
}

impl<'ast> Visit<'ast> for Visitor<'_> {
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        let test = is_test_only(&item.attrs, self.exclude_boot_tests);
        self.scoped(item.sig.ident.to_string(), true, test, |v| syn::visit::visit_item_fn(v, item));
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        let test = is_test_only(&item.attrs, self.exclude_boot_tests);
        self.scoped(item.sig.ident.to_string(), true, test, |v| {
            syn::visit::visit_impl_item_fn(v, item)
        });
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        let test = is_test_only(&item.attrs, self.exclude_boot_tests);
        self.scoped(item.sig.ident.to_string(), true, test, |v| {
            syn::visit::visit_trait_item_fn(v, item)
        });
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let test = is_test_only(&item.attrs, self.exclude_boot_tests);
        self.scoped(type_name(&item.self_ty), false, test, |v| syn::visit::visit_item_impl(v, item));
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        let test = is_test_only(&item.attrs, self.exclude_boot_tests);
        self.scoped(item.ident.to_string(), false, test, |v| syn::visit::visit_item_trait(v, item));
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        let test = is_test_only(&item.attrs, self.exclude_boot_tests);
        if item.content.is_none() {
            if let Some(child) = module_file(self.file, &item.ident.to_string(), &item.attrs) {
                if test || self.test_depth > 0 {
                    self.scan.test_modules.insert(child.clone());
                }
                self.scan.children.push((self.file.to_path_buf(), child));
            }
            return;
        }
        self.scoped(item.ident.to_string(), false, test, |v| syn::visit::visit_item_mod(v, item));
    }

    fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
        let test = is_test_only(&item.attrs, self.exclude_boot_tests);
        self.scoped(format!("static {}", item.ident), true, test, |v| {
            syn::visit::visit_item_static(v, item)
        });
    }

    fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
        let test = is_test_only(&item.attrs, self.exclude_boot_tests);
        self.scoped(format!("const {}", item.ident), true, test, |v| {
            syn::visit::visit_item_const(v, item)
        });
    }

    fn visit_stmt(&mut self, stmt: &'ast syn::Stmt) {
        let attrs: &[syn::Attribute] = match stmt {
            syn::Stmt::Local(local) => &local.attrs,
            syn::Stmt::Macro(mac) => &mac.attrs,
            _ => &[],
        };
        let test = is_test_only(attrs, self.exclude_boot_tests);
        self.test_depth += usize::from(test);
        syn::visit::visit_stmt(self, stmt);
        self.test_depth -= usize::from(test);
    }

    fn visit_expr(&mut self, expr: &'ast syn::Expr) {
        let attrs: &[syn::Attribute] = match expr {
            syn::Expr::Block(b) => &b.attrs,
            syn::Expr::Call(c) => &c.attrs,
            syn::Expr::MethodCall(m) => &m.attrs,
            syn::Expr::Macro(m) => &m.attrs,
            _ => &[],
        };
        let test = is_test_only(attrs, self.exclude_boot_tests);
        self.test_depth += usize::from(test);
        syn::visit::visit_expr(self, expr);
        self.test_depth -= usize::from(test);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let syn::Expr::Path(path) = &*call.func {
            let segments: Vec<String> = path.path.segments.iter().map(|s| s.ident.to_string()).collect();
            if let [.., ty, function] = segments.as_slice() {
                if ALLOCATING_CALLS.iter().any(|(t, f)| t == ty && f == function) {
                    let extent = (path.path.segments.first().unwrap().ident.span(), call.paren_token.span.close());
                    self.record(line_of(path.path.segments.last().unwrap().ident.span()), extent, true,
                        &format!("{ty}::{function}"));
                }
            }
        }
        syn::visit::visit_expr_call(self, call);
    }

    fn visit_expr_try(&mut self, tried: &'ast syn::ExprTry) {
        self.tried = matches!(&*tried.expr, syn::Expr::MethodCall(_));
        syn::visit::visit_expr_try(self, tried);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        let name = call.method.to_string();
        // The collections' reserve and reserve_exact take one argument, give
        // nothing that `?` could take, and are never called on `self`; any other
        // call of that name is some other type's method.
        let tried = std::mem::take(&mut self.tried);
        let own = matches!(&*call.receiver, syn::Expr::Path(path) if path.path.is_ident("self"));
        let other_reserve = matches!(name.as_str(), "reserve" | "reserve_exact")
            && (call.args.len() != 1 || tried || own);
        if ALLOCATING_METHODS.contains(&name.as_str()) && !other_reserve {
            let unconditional = matches!(
                name.as_str(),
                "reserve" | "reserve_exact" | "collect" | "to_vec" | "to_string" | "to_owned"
            );
            let extent = (call.receiver.span(), call.paren_token.span.close());
            self.record(line_of(call.method.span()), extent, unconditional, &name);
        }
        syn::visit::visit_expr_method_call(self, call);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        self.macro_body(mac);
    }
}

fn scan_kernel() -> Scan {
    scan_kernel_with_boot_tests(true)
}

fn scan_kernel_with_boot_tests(include_boot_tests: bool) -> Scan {
    let root = repo();
    let mut files = Vec::new();
    rust_files(&root.join("kernel/src"), &mut files);
    let mut scan = Scan::default();
    let mut per_file = Vec::new();
    for file in &files {
        let source = std::fs::read_to_string(file).unwrap();
        let parsed = syn::parse_file(&source)
            .unwrap_or_else(|error| panic!("{} does not parse: {error}", file.display()));
        let rel = file.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
        let rel = rel.trim_start_matches("./").to_string();
        let mut file_scan = Scan::default();
        let lines = std::iter::once(0).chain(source.match_indices('\n').map(|(at, _)| at + 1)).collect();
        Visitor {
            file,
            source: &source,
            lines,
            rel,
            scope: Vec::new(),
            in_fn: 0,
            test_depth: 0,
            exclude_boot_tests: !include_boot_tests,
            tried: false,
            scan: &mut file_scan,
        }
        .visit_file(&parsed);
        scan.test_modules.extend(file_scan.test_modules.iter().cloned());
        scan.children.extend(file_scan.children.iter().cloned());
        per_file.push((file.clone(), file_scan));
    }
    // A module declared from a test-only file is test-only too.
    let canonical = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let mut test_files: BTreeSet<PathBuf> = scan.test_modules.iter().map(|p| canonical(p)).collect();
    loop {
        let before = test_files.len();
        for (parent, child) in &scan.children {
            if test_files.contains(&canonical(parent)) {
                test_files.insert(canonical(child));
            }
        }
        if test_files.len() == before {
            break;
        }
    }
    for (file, file_scan) in per_file {
        if !test_files.contains(&canonical(&file)) {
            scan.sites.extend(file_scan.sites);
            scan.unconditional.extend(file_scan.unconditional);
            scan.unconditional_apis.extend(file_scan.unconditional_apis);
            scan.all_apis.extend(file_scan.all_apis);
            scan.calls.extend(file_scan.calls);
        }
    }
    scan
}

#[derive(Debug)]
struct Row {
    file: String,
    owner: String,
    functions: Vec<String>,
}

/// Parse and check the inventory's rows: each names a known owner, the error
/// surfaced, the rollback point and at least one function.
fn rows(inventory: &Value) -> Result<Vec<Row>, String> {
    let rows = inventory.get("rows").and_then(Value::as_array).ok_or("no `rows` array")?;
    let mut out = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let text = |key: &str| -> Result<String, String> {
            match row.get(key).and_then(Value::as_str).map(str::trim) {
                Some(value) if !value.is_empty() => Ok(value.to_string()),
                _ => Err(format!("row {index} has no `{key}`: {row}")),
            }
        };
        let (file, owner) = (text("file")?, text("owner")?);
        text("error")?;
        text("rollback")?;
        if !OWNERS.contains(&owner.as_str()) {
            return Err(format!("row {index} names unknown owner `{owner}`"));
        }
        let functions: Vec<String> = row
            .get("functions")
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        if functions.is_empty() || functions.iter().any(|f| f.trim().is_empty()) {
            return Err(format!("row {index} names no function: {row}"));
        }
        out.push(Row { file, owner, functions });
    }
    Ok(out)
}

fn inventory() -> Value {
    let path = repo().join("docs/plans/e1-oom-inventory.json");
    let text = std::fs::read_to_string(&path).unwrap();
    libjson::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn e1_11_file(file: &str) -> bool {
    let Some(path) = file.strip_prefix("kernel/src/") else {
        return false;
    };
    (path == "interrupts.rs"
        || ["syscall/", "time/", "random/", "interrupts/"]
            .iter()
            .any(|dir| path.starts_with(dir)))
        && !matches!(path, "syscall/mmap.rs" | "syscall/memory.rs" | "syscall/signal.rs")
}

#[test]
fn e1_11_has_no_infallible_runtime_allocations() {
    let rows = rows(&inventory()).unwrap();
    let other_lanes: BTreeSet<_> = rows
        .iter()
        .filter(|row| matches!(row.owner.as_str(), "E1-12" | "E1-13" | "E1-14"))
        .flat_map(|row| row.functions.iter().map(move |f| (row.file.as_str(), f.as_str())))
        .collect();
    let scan = scan_kernel();
    let sites: Vec<_> = scan.sites
        .iter()
        .filter(|((file, function), _)| {
            e1_11_file(file) && !other_lanes.contains(&(file.as_str(), function.as_str()))
        })
        .map(|((file, function), line)| format!("{file}:{line} {function}"))
        .collect();
    assert!(sites.is_empty(), "E1-11 allocation sites:\n{}", sites.join("\n"));
}

/// E1-16: `net/` and `socket/` have no unconditional allocation, each
/// conditional site (a `push`, `insert` or `extend` the scan cannot tell
/// from an unreserved one) lies in a function whose row is converted and so
/// names the reservation that backs it, and each E1-16 row is converted.
#[test]
fn e1_16_has_no_unreserved_runtime_allocations() {
    let inventory = inventory();
    let rows = inventory["rows"].as_array().unwrap();
    let converted: BTreeSet<(String, String)> = rows.iter()
        .filter(|row| row["status"] == "converted")
        .flat_map(|row| {
            let file = row["file"].as_str().unwrap().to_string();
            row["functions"].as_array().unwrap().iter()
                .map(move |f| (file.clone(), f.as_str().unwrap().to_string()))
        })
        .collect();
    let net_or_socket = |file: &str| {
        file.starts_with("kernel/src/net/") || file.starts_with("kernel/src/socket/")
    };
    let scan = scan_kernel();
    let mut sites: Vec<_> = scan.sites.iter()
        .filter(|(site @ (file, _), _)| {
            net_or_socket(file)
                && (scan.unconditional.contains_key(*site) || !converted.contains(*site))
        })
        .map(|((file, function), line)| format!("{file}:{line} {function}"))
        .collect();
    for row in rows {
        if row["owner"] == "E1-16" && row["status"] != "converted" {
            sites.push(format!("row not converted: {} {}", row["file"], row["functions"]));
        }
    }
    assert!(sites.is_empty(), "E1-16 allocation sites:\n{}", sites.join("\n"));
}

#[test]
fn e1_17_has_no_unreserved_runtime_allocations() {
    let rows = rows(&inventory()).unwrap();
    let reserved: BTreeSet<_> = rows.iter()
        .filter(|row| row.owner == "E1-17")
        .flat_map(|row| row.functions.iter().map(move |f| (row.file.as_str(), f.as_str())))
        .filter(|(_, f)| *f != "PipeBuffer::add_read_waiter")
        .collect();
    let scan = scan_kernel();
    let sites: Vec<_> = scan.sites.iter()
        .filter(|(site @ (file, function), _)| {
            file.starts_with("kernel/src/ipc/")
                && file != "kernel/src/ipc/fd.rs"
                && (scan.unconditional.contains_key(*site)
                    || !reserved.contains(&(file.as_str(), function.as_str())))
        })
        .map(|((file, function), line)| format!("{file}:{line} {function}"))
        .collect();
    assert!(sites.is_empty(), "E1-17 allocation sites:\n{}", sites.join("\n"));
}

#[test]
fn e1_18_has_no_unreserved_storage_allocations() {
    let scan = scan_kernel();
    let sites: Vec<_> = scan.unconditional.iter()
        .filter(|((file, _), _)| {
            file.starts_with("kernel/src/block/")
                || file.starts_with("kernel/src/drivers/ahci/")
                || file.starts_with("kernel/src/drivers/nvme/")
                || file.starts_with("kernel/src/drivers/virtio/block")
        })
        .map(|((file, function), line)| format!("{file}:{line} {function}"))
        .collect();
    assert!(sites.is_empty(), "E1-18 allocation sites:\n{}", sites.join("\n"));
}

/// E1-15: BreenFS and ext2 have no allocation that an earlier reservation
/// cannot back, and each of their inventory rows is converted. The only
/// exceptions are named rows: a `test` row is built only with a test feature,
/// and an `ordered-map` row names the `collect` builds of a `BTreeMap` or
/// `BTreeSet` in its function, which `alloc` gives no fallible insert (plan
/// 14.4). Such a row excepts exactly its `collects` count of `collect` sites;
/// any other unconditional site in that function is reported.
#[test]
fn e1_15_has_no_unreserved_filesystem_allocations() {
    let filesystem = |file: &str| {
        file.starts_with("kernel/src/fs/breenfs/") || file.starts_with("kernel/src/fs/ext2/")
    };
    let inventory = inventory();
    let rows = inventory["rows"].as_array().unwrap();
    let functions = |row: &Value| -> Vec<(String, String)> {
        let file = row["file"].as_str().unwrap().to_string();
        row["functions"].as_array().unwrap().iter()
            .map(|f| (file.clone(), f.as_str().unwrap().to_string()))
            .collect()
    };
    let test_only: BTreeSet<(String, String)> = rows.iter()
        .filter(|row| row["owner"] == "test")
        .flat_map(functions)
        .collect();
    let mut ordered: BTreeMap<(String, String), u64> = BTreeMap::new();
    for row in rows.iter().filter(|row| row["owner"] == "E1-15" && row["status"] == "ordered-map") {
        let collects = row["collects"].as_u64()
            .unwrap_or_else(|| panic!("ordered-map row has no `collects` count: {row}"));
        for site in functions(row) {
            ordered.insert(site, collects);
        }
    }
    let scan = scan_kernel();
    let mut sites: Vec<String> = Vec::new();
    for (site @ (file, function), line) in &scan.unconditional {
        if !filesystem(file) || test_only.contains(site) {
            continue;
        }
        let Some(&collects) = ordered.get(site) else {
            sites.push(format!("{file}:{line} {function}"));
            continue;
        };
        let apis = &scan.unconditional_apis[site];
        let builds = apis.iter().filter(|(_, api)| api == "collect").count() as u64;
        for (line, api) in apis.iter().filter(|(_, api)| api != "collect") {
            sites.push(format!("{file}:{line} {function} ({api} beside its ordered-map row)"));
        }
        if builds != collects {
            sites.push(format!("{file}:{line} {function} has {builds} collect sites; its ordered-map row names {collects}"));
        }
    }
    for row in rows {
        if row["owner"] == "E1-15" && row["status"] != "converted" && row["status"] != "ordered-map" {
            sites.push(format!("row not converted: {} {}", row["file"], row["functions"]));
        }
    }
    assert!(sites.is_empty(), "E1-15 allocation sites:\n{}", sites.join("\n"));
}

/// E1-12: the memory syscalls, their placement and advice helpers, and
/// `memory/` have no allocation that an earlier reservation cannot back, and
/// each E1-12 row is converted. Code built only with a test feature is outside
/// the rule, and so is a site whose row names another conversion PR: a caller
/// there still uses the infallible form (DEV-69).
#[test]
fn e1_12_has_no_unreserved_memory_allocations() {
    let memory = |file: &str| {
        file.starts_with("kernel/src/memory/")
            || matches!(
                file,
                "kernel/src/syscall/mmap.rs"
                    | "kernel/src/syscall/memory.rs"
                    | "kernel/src/syscall/memory_advice.rs"
                    | "kernel/src/syscall/memory_common.rs"
            )
    };
    let inventory = inventory();
    let rows = inventory["rows"].as_array().unwrap();
    let elsewhere: BTreeSet<(String, String)> = rows.iter()
        .filter(|row| row["owner"] != "E1-12" && row["owner"] != "E1-4")
        .flat_map(|row| {
            let file = row["file"].as_str().unwrap().to_string();
            row["functions"].as_array().unwrap().iter()
                .map(move |f| (file.clone(), f.as_str().unwrap().to_string()))
        })
        .collect();
    let scan = scan_kernel_with_boot_tests(false);
    let mut sites: Vec<String> = scan.unconditional_apis.iter()
        .filter(|(site @ (file, _), _)| memory(file) && !elsewhere.contains(*site))
        .flat_map(|((file, function), apis)| {
            apis.iter().map(move |(line, api)| format!("{file}:{line} {function} ({api})"))
        })
        .collect();
    for row in rows {
        if row["owner"] == "E1-12" && row["status"] != "converted" {
            sites.push(format!("row not converted: {} {}", row["file"], row["functions"]));
        }
    }
    assert!(sites.is_empty(), "E1-12 allocation sites:\n{}", sites.join("\n"));
}

/// The files E1-13 converts: process and thread lifecycle (`process/`,
/// `task/`, `arch_impl/`, exec and the thread-local and descriptor-table
/// setup it reaches) and signals (`signal/`, `syscall/signal.rs`), plus the
/// child construction in `syscall/clone.rs`.
fn e1_13_file(file: &str) -> bool {
    let Some(path) = file.strip_prefix("kernel/src/") else {
        return false;
    };
    ["process/", "task/", "arch_impl/", "signal/"].iter().any(|dir| path.starts_with(dir))
        || matches!(
            path,
            "syscall/signal.rs" | "syscall/clone.rs" | "exec_elf.rs" | "gdt.rs" | "tls.rs"
        )
}

/// E1-13: process and thread lifecycle and signals have no allocation that an
/// earlier reservation cannot back, and each E1-13 row is converted. Code built
/// only with a test feature is outside the rule, and so is a site whose only
/// rows name another conversion PR (DEV-69); a function listed by E1-13 and by
/// another PR (fork's descriptor preparation is E1-14a's) is E1-13's to clear.
/// The exit and group-kill bookkeeping's `exit-path` exception is closed
/// (E1-13b): those paths build no list, so their row is converted too.
#[test]
fn e1_13_has_no_unreserved_lifecycle_allocations() {
    let inventory = inventory();
    let rows = inventory["rows"].as_array().unwrap();
    let sites_of = |row: &Value| -> Vec<(String, String)> {
        let file = row["file"].as_str().unwrap().to_string();
        row["functions"].as_array().unwrap().iter()
            .map(|f| (file.clone(), f.as_str().unwrap().to_string()))
            .collect()
    };
    let mine: BTreeSet<(String, String)> = rows.iter()
        .filter(|row| row["owner"] == "E1-13")
        .flat_map(sites_of)
        .collect();
    let elsewhere: BTreeSet<(String, String)> = rows.iter()
        .filter(|row| row["owner"] != "E1-13" && row["owner"] != "E1-4")
        .flat_map(sites_of)
        .filter(|site| !mine.contains(site))
        .collect();
    let scan = scan_kernel_with_boot_tests(false);
    // `BREENIX_OOM_E1_13_DUMP=<file>` lists the sites in E1-13's files,
    // conditional ones included, for reviewing a row's reservations.
    if let Ok(dump) = std::env::var("BREENIX_OOM_E1_13_DUMP") {
        let list: Vec<String> = scan.all_apis.iter()
            .filter(|(site @ (file, _), _)| e1_13_file(file) && !elsewhere.contains(*site))
            .flat_map(|((file, function), apis)| {
                apis.iter().map(move |(line, api)| format!("{file}:{line} {function} ({api})"))
            })
            .collect();
        std::fs::write(dump, list.join("\n")).unwrap();
    }
    let mut sites: Vec<String> = scan.unconditional_apis.iter()
        .filter(|(site @ (file, _), _)| e1_13_file(file) && !elsewhere.contains(*site))
        .flat_map(|((file, function), apis)| {
            apis.iter().map(move |(line, api)| format!("{file}:{line} {function} ({api})"))
        })
        .collect();
    let slab = ("kernel/src/memory/slab.rs".to_string(), "SlabBox::clone".to_string());
    if scan.sites.contains_key(&slab) {
        sites.push("kernel/src/memory/slab.rs SlabBox::clone: SignalTable is still cloned infallibly".into());
    }
    for row in rows {
        if row["owner"] != "E1-13" {
            continue;
        }
        if row["status"] != "converted" {
            sites.push(format!("row not converted: {} {}", row["file"], row["functions"]));
        }
    }
    assert!(sites.is_empty(), "E1-13 allocation sites ({}):\n{}", sites.len(), sites.join("\n"));
}

#[test]
fn e1_19_has_no_unreserved_device_and_ui_allocations() {
    let scan = scan_kernel();
    let sites: Vec<_> = scan.unconditional.iter()
        .filter(|((file, _), _)| {
            let path = file.strip_prefix("kernel/src/").unwrap_or(file);
            let subsystem = path.split('/').next().unwrap();
            matches!(subsystem, "drivers" | "gpu" | "console" | "tty" | "graphics" | "window" | "input" | "keyboard")
                && !["drivers/ahci/", "drivers/nvme/", "drivers/virtio/block"].iter()
                    .any(|prefix| path.starts_with(prefix))
        })
        .map(|((file, function), line)| format!("{file}:{line} {function}"))
        .collect();
    assert!(sites.is_empty(), "E1-19 allocation sites:\n{}", sites.join("\n"));
}

#[test]
fn every_runtime_allocation_site_has_an_owner() {
    let scan = scan_kernel();
    let rows = rows(&inventory()).unwrap();
    let owned: BTreeSet<(&str, &str)> = rows
        .iter()
        .flat_map(|row| row.functions.iter().map(move |f| (row.file.as_str(), f.as_str())))
        .collect();
    let unowned: Vec<(&(String, String), &usize)> = scan
        .sites
        .iter()
        .filter(|((file, function), _)| !owned.contains(&(file.as_str(), function.as_str())))
        .collect();
    if let Ok(dump) = std::env::var("BREENIX_OOM_INVENTORY_DUMP") {
        let list: Vec<Value> = unowned
            .iter()
            .map(|((file, function), line)| libjson::json!({"file": file, "function": function, "line": line}))
            .collect();
        std::fs::write(dump, libjson::to_string_pretty(&list)).unwrap();
    }
    let shown: Vec<String> = unowned
        .iter()
        .take(40)
        .map(|((file, function), line)| format!("  {file}:{line} {function}"))
        .collect();
    assert!(
        unowned.is_empty(),
        "{} of {} runtime allocation sites have no inventory row, for example:\n{}",
        unowned.len(),
        scan.sites.len(),
        shown.join("\n")
    );
}

/// A row with a `site` describes one allocation site of its one function: the
/// site's call text as the scan records it (`calls`). Once any row splits a
/// function that way, each of the function's sites needs a row of its own,
/// so no description covers a site it does not name, and a row naming the
/// whole function beside them is refused. Returns one line per violation.
fn site_row_errors(calls: &BTreeMap<(String, String), Vec<String>>, inventory: &Value) -> Vec<String> {
    let rows = inventory["rows"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut errors = Vec::new();
    let mut split: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for (index, row) in rows.iter().enumerate() {
        let Some(site) = row.get("site") else { continue };
        let functions = row["functions"].as_array().map(Vec::as_slice).unwrap_or_default();
        match (site.as_str().map(str::trim), functions) {
            (Some(site), [function]) if !site.is_empty() && function.is_string() => {
                let key = (row["file"].as_str().unwrap_or_default().to_string(), function.as_str().unwrap().to_string());
                split.entry(key).or_default().push(site.to_string());
            }
            _ => errors.push(format!("row {index}: a `site` row names one call of exactly one function: {row}")),
        }
    }
    for ((file, function), claimed) in &split {
        for (index, row) in rows.iter().enumerate() {
            let names = row["functions"].as_array().is_some_and(|list| list.iter().any(|f| f == function.as_str()));
            if row["file"] == file.as_str() && names && row.get("site").is_none() {
                errors.push(format!("row {index}: {file} {function} has site rows, so it needs no whole-function row"));
            }
        }
        let sites = calls.get(&(file.clone(), function.clone())).map(Vec::as_slice).unwrap_or_default();
        for site in claimed {
            if !sites.contains(site) {
                errors.push(format!("{file} {function}: no site `{site}`; its sites are {sites:?}"));
            }
        }
        for site in sites {
            match claimed.iter().filter(|c| *c == site).count() {
                1 => {}
                0 => errors.push(format!("{file} {function}: site `{site}` has no row of its own")),
                n => errors.push(format!("{file} {function}: site `{site}` has {n} rows")),
            }
        }
    }
    errors
}

#[test]
fn each_site_of_a_split_function_has_its_own_row() {
    let errors = site_row_errors(&scan_kernel().calls, &inventory());
    assert!(errors.is_empty(), "site rows:\n{}", errors.join("\n"));
}

#[test]
fn a_split_function_with_an_undescribed_site_is_refused() {
    let file = "kernel/src/x.rs";
    let calls = BTreeMap::from([(
        (file.to_string(), "read".to_string()),
        vec!["a.extend_from_slice(&b)".to_string(), "a.extend_from_slice(&b) #2".to_string(), "c.push(d)".to_string()],
    )]);
    let row = |site: Option<&str>| {
        let mut row = libjson::json!({ "file": file, "functions": ["read"] });
        if let Some(site) = site {
            row["site"] = site.into();
        }
        row
    };
    let check = |rows: Vec<Value>| site_row_errors(&calls, &libjson::json!({ "rows": rows }));
    let whole = [row(Some("a.extend_from_slice(&b)")), row(Some("a.extend_from_slice(&b) #2")), row(Some("c.push(d)"))];
    assert!(check(whole.to_vec()).is_empty());
    // A whole-function row stands for the function's 3 sites while no row
    // splits it.
    assert!(check(vec![row(None)]).is_empty());
    // Each of these 5 row sets fails: a site with no row, a site named twice,
    // a stale site, a whole-function row beside site rows, and a site row
    // naming two functions.
    assert_eq!(check(whole[..2].to_vec()).len(), 1);
    assert_eq!(check([&whole[..], &whole[2..]].concat()).len(), 1);
    assert_eq!(check([&whole[..], &[row(Some("c.push(e)"))]].concat()).len(), 1);
    assert_eq!(check([&whole[..], &[row(None)]].concat()).len(), 1);
    let mut two = row(Some("c.push(d)"));
    two["functions"] = libjson::json!(["read", "write"]);
    assert_eq!(check([&whole[..2], &[two]].concat()).len(), 2);
}

/// The x86-64 handler frame's xstate image is written from the thread's own
/// signal scratch (`FpuState::standard`), which is allocated, fallibly, with
/// the thread. Delivery therefore has no allocation to refuse: a refusal there
/// left the signal pending, to be retried at the next return, and the fallback
/// trampoline was already on the user stack by then (#3383 review).
#[test]
fn x86_signal_frame_install_allocates_nothing() {
    let file = "kernel/src/signal/delivery.rs";
    let function = "install_user_handler_x86_64";
    let scan = scan_kernel();
    let apis = scan.all_apis.get(&(file.to_string(), function.to_string()));
    assert!(apis.is_none(), "{file} {function} allocates: {apis:?}");
    let source = std::fs::read_to_string(repo().join(file)).unwrap();
    let start = source.find(&format!("fn {function}(")).expect("installer present");
    let body = &source[start..start + source[start..].find("\n}\n").unwrap()];
    for fallible in ["try_reserve", "Vec::new", "Box::try_new"] {
        assert!(!body.contains(fallible), "{file} {function} calls {fallible}");
    }
}

#[test]
fn a_row_without_owner_error_or_rollback_is_refused() {
    let complete = libjson::json!({
        "file": "kernel/src/x.rs", "owner": "E1-14", "error": "ENOMEM",
        "rollback": "before the fd is published", "functions": ["open"]
    });
    assert!(rows(&libjson::json!({ "rows": [complete.clone()] })).is_ok());
    for key in ["owner", "error", "rollback"] {
        for value in [Value::Null, Value::String(String::new())] {
            let mut row = complete.clone();
            row[key] = value;
            assert!(
                rows(&libjson::json!({ "rows": [row] })).is_err(),
                "a row whose `{key}` is empty passed"
            );
        }
    }
    let mut unknown = complete.clone();
    unknown["owner"] = Value::String("E1-99".into());
    assert!(rows(&libjson::json!({ "rows": [unknown] })).is_err());
    let mut bare = complete;
    bare["functions"] = libjson::json!([]);
    assert!(rows(&libjson::json!({ "rows": [bare] })).is_err());
}

#[test]
fn the_inventory_rows_are_complete() {
    rows(&inventory()).unwrap();
}

#[test]
fn e1_20_has_no_unreserved_diagnostic_allocations() {
    // Boot-feature oracles are accounted for by the owner scan and converted in E1-21.
    let scan = scan_kernel_with_boot_tests(false);
    let sites: Vec<_> = scan.unconditional.iter()
        .filter(|((file, _), _)| {
            let path = file.strip_prefix("kernel/src/").unwrap_or(file);
            ["fs/procfs/", "capture/", "tracing/", "serial/", "test_control/"]
                .iter().any(|prefix| path.starts_with(prefix))
                || matches!(path, "log_buffer.rs" | "serial.rs" | "serial_aarch64.rs"
                    | "serial_line.rs" | "serial_writer.rs" | "irq_log.rs" | "log_notice.rs"
                    | "log_ring.rs" | "test_control.rs")
        })
        .map(|((file, function), line)| format!("{file}:{line} {function}"))
        .collect();
    assert!(sites.is_empty(), "E1-20 allocation sites:\n{}", sites.join("\n"));
}
