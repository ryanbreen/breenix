//! Effort-suite manifests (`docs/suites/<id>.json`, see `docs/suites/README.md`).
//!
//! Each manifest has the shape Vigil reads, with ids that are lowercase words joined by
//! '-'. A manifest with cases has a suite binary that is built and installed, and the
//! categories and cases in the table its `main` runs (the `static` Suite in
//! `userspace/programs/src/suite_<id>.rs`, or in `suite_<id>/main.rs` with case tables in
//! its modules, read from the parsed source) are the
//! manifest's categories that have cases, in the same order with the same titles. Each suite source has
//! a manifest. A category with no cases yet is planned: the binary leaves it out, and a
//! manifest in which each category is planned is a skeleton with no suite source
//! (docs/suites/README.md, "Planned categories"). A category marked `"hostRunner": true` is
//! checked by its host runner and left out of the guest binary.
//!
//! The efforts in `docs/efforts/path.json` that name their targets name known ones (`targets`,
//! docs/efforts/README.md).

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

#[path = "../libs/libuitest/src/schema.rs"]
mod frame_schema;
mod frame_case {
    pub type CaseResult = Result<(), String>;
    pub fn fail(message: impl Into<String>) -> CaseResult { Err(message.into()) }
}
#[path = "ui_frames/schema_cases.rs"]
mod frame_cases;

fn validate_frame_checks(value: &Value, frame: Option<(u32,u32)>, formulas: &[frame_schema::Formula]) -> Result<Vec<frame_schema::Check>, String> {
    let values = value.as_array().ok_or("frameChecks: expected array")?;
    let mut checks: Vec<frame_schema::Check> = Vec::new();
    for value in values {
        let previous = checks.iter().rev().find(|c|value["source"]==c.source && value["case"]==c.case);
        let check = frame_schema::validate(value, &frame_schema::Context {frame, formulas, previous})?;
        if checks.iter().any(|c|c.case==check.case && c.check==check.check) {
            return Err(format!("frameChecks: duplicate check {} in {}",check.check,check.case));
        }
        checks.push(check);
    }
    Ok(checks)
}


fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Lowercase words of a-z and 0-9 joined by single '-'.
fn is_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .split('-')
            .all(|word| !word.is_empty() && word.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
}

/// A category or case as the manifest or the source names it. A case's `checks` are its
/// declared frame checks, in order: the source's `.checks(&[...])`, the manifest's
/// `frameChecks` entries for that case. The runner fails a declared check without a FRAME
/// record and refuses an undeclared one, so the two must agree.
/// claim-lint:ok: libs/libbreenix/src/suite_result.rs (Accounting::accept_record, Accounting::problem).
#[derive(Debug, PartialEq, Default)]
struct Entry {
    id: String,
    title: String,
    checks: Vec<String>,
    targets: Vec<String>,
}

#[derive(Debug, PartialEq)]
struct Category {
    entry: Entry,
    cases: Vec<Entry>,
}

struct Manifest {
    id: String,
    title: String,
    categories: Vec<Category>,
    host_runner: Option<String>,
    /// Categories scored by a host runner (`"hostRunner": true` on the category).
    host_categories: Vec<String>,
}

impl Manifest {
    /// Each category is planned: the suite has no cases, no source and no binary yet.
    fn is_skeleton(&self) -> bool {
        self.categories.iter().all(|category| category.cases.is_empty())
    }
}

/// A manifest value in which each category has an empty case list (`Manifest::is_skeleton`).
fn is_skeleton_value(manifest: &Value) -> bool {
    manifest["categories"].as_array().into_iter().flatten()
        .all(|category| category["cases"].as_array().is_some_and(|cases| cases.is_empty()))
}

fn text<'a>(object: &'a Map<String, Value>, key: &str, at: &str, errors: &mut Vec<String>) -> &'a str {
    match object.get(key) {
        Some(Value::String(text)) if !text.trim().is_empty() && !text.contains('\n') => text,
        Some(Value::String(_)) => {
            errors.push(format!("{at}: \"{key}\" must be non-empty text on one line"));
            ""
        }
        _ => {
            errors.push(format!("{at}: \"{key}\" must be a string"));
            ""
        }
    }
}

fn keys(object: &Map<String, Value>, expected: &[&str], at: &str, errors: &mut Vec<String>) {
    for key in object.keys() {
        if !expected.contains(&key.as_str()) {
            errors.push(format!("{at}: unexpected key \"{key}\" (expected {expected:?})"));
        }
    }
    for key in expected {
        if !object.contains_key(*key) {
            errors.push(format!("{at}: missing key \"{key}\""));
        }
    }
}

fn entry(value: &Value, at: &str, extra: &[&str], errors: &mut Vec<String>) -> Option<Entry> {
    let Value::Object(object) = value else {
        errors.push(format!("{at}: must be an object"));
        return None;
    };
    let mut expected = vec!["id", "title"];
    expected.extend_from_slice(extra);
    keys(object, &expected, at, errors);
    let id = text(object, "id", at, errors);
    if !id.is_empty() && !is_id(id) {
        errors.push(format!("{at}: id {id:?} is not lowercase words joined by '-'"));
    }
    let title = text(object, "title", at, errors);
    Some(Entry { id: id.to_string(), title: title.to_string(), ..Entry::default() })
}

/// The runner of host-run categories in a suite whose binary runs the others.
fn category_host_runners(suite: &str) -> &'static [&'static str] {
    match suite {
        "filesystem" => &[
            "scripts/metal/breenfs_replay.py",
            "scripts/vm-artifacts.py",
            "scripts/metal/metal_migration.py",
        ],
        _ => &["scripts/metal/server-suite"],
    }
}

/// Check one manifest's shape, returning what it lists.
fn read_manifest(path: &Path, errors: &mut Vec<String>) -> Option<Manifest> {
    let at = path.file_name().unwrap().to_string_lossy().to_string();
    let source = fs::read_to_string(path).unwrap_or_default();
    let value: Value = match serde_json::from_str(&source) {
        Ok(value) => value,
        Err(error) => {
            errors.push(format!("{at}: not JSON: {error}"));
            return None;
        }
    };
    let Value::Object(object) = &value else {
        errors.push(format!("{at}: must be a JSON object"));
        return None;
    };
    let mut expected = vec!["id", "title", "area", "summary", "binary", "categories"];
    if let Some(memory) = object.get("minimumGuestMemory") {
        expected.push("minimumGuestMemory");
        if !memory.as_object().is_some_and(|fields| {
            fields.len() == 2
                && fields.get("mib").and_then(Value::as_u64).is_some_and(|mib| mib > 0)
                && fields.get("derivation").and_then(Value::as_str)
                    .is_some_and(|text| !text.trim().is_empty())
        }) {
            errors.push(format!("{at}: minimumGuestMemory needs positive integer mib and a derivation"));
        }
    }
    // A suite whose cases measure time waits for a quiet host before it boots.
    if let Some(sensitive) = object.get("timingSensitive") {
        expected.push("timingSensitive");
        if sensitive != &Value::Bool(true) {
            errors.push(format!("{at}: timingSensitive is true when present"));
        }
    }
    if let Some(checks) = object.get("diskChecks") {
        expected.push("diskChecks");
        match checks.as_array() {
            Some(checks) if !checks.is_empty() => {
                let mut paths = HashSet::new();
                for check in checks {
                    let Some(check) = check.as_object() else {
                        errors.push(format!("{at}: disk check must be an object"));
                        continue;
                    };
                    keys(check, &["path", "length", "byte"], &at, errors);
                    let path = text(check, "path", &at, errors);
                    if !path.starts_with('/') || !paths.insert(path) {
                        errors.push(format!("{at}: disk check needs a unique absolute guest path"));
                    }
                    if !check.get("length").and_then(Value::as_u64).is_some_and(|n| n > 0)
                        || !check.get("byte").and_then(Value::as_u64).is_some_and(|n| n <= 255)
                    {
                        errors.push(format!("{at}: disk check needs a positive length and a byte"));
                    }
                }
            }
            _ => errors.push(format!("{at}: diskChecks must be a nonempty array")),
        }
        // The host reads the disk after the boot, so in a boot of several suites no suite may run after this one.
        if object.get("sequence") != Some(&Value::String("last".into())) {
            errors.push(format!("{at}: a suite with diskChecks runs last in a multi-suite boot: set \"sequence\": \"last\""));
        }
    }
    // Where the suite must run in a boot of several suites (docs/suites/README.md, "Several suites in one boot").
    if let Some(place) = object.get("sequence") {
        expected.push("sequence");
        if place != "first" && place != "last" {
            errors.push(format!("{at}: sequence is \"first\" or \"last\" when present"));
        }
    }
    // A suite that renders through a 3D GPU; launchers for targets without one leave it out of a resolved list.
    if let Some(needs) = object.get("needs3dGpu") {
        expected.push("needs3dGpu");
        if needs != &Value::Bool(true) {
            errors.push(format!("{at}: needs3dGpu is true when present"));
        }
    }
    if let Some(host) = object.get("hostRunner") {
        expected.push("hostRunner");
        if host != &Value::Bool(true) {
            errors.push(format!("{at}: hostRunner is true when present"));
        }
    }
    if let Some(aggregate) = object.get("aggregate") {
        expected.push("aggregate");
        let valid = aggregate.as_str().and_then(|value| value.strip_prefix("after E"))
            .and_then(|value| value.split_once(' '))
            .and_then(|(effort, version)| version.split_once('.').map(|(major, minor)| (effort, major, minor)))
            .is_some_and(|(effort, major, minor)| [effort, major, minor].iter()
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())));
        if !valid {
            errors.push(format!("{at}: aggregate must match after E[0-9]+ [0-9]+\\.[0-9]+"));
        }
    }
    let mut frame_checks: Vec<(String, String)> = Vec::new();
    if let Some(checks) = object.get("frameChecks") {
        expected.push("frameChecks");
        let formulas = if value["id"] == "ui-testing" { frame_cases::FORMULAS } else { &[] };
        match validate_frame_checks(checks, None, formulas) {
            Ok(checks) => for check in checks {
                frame_checks.push((check.case.to_string(), check.check.to_string()));
                let bound = value["categories"].as_array().is_some_and(|cats|cats.iter().any(|cat|
                    cat["cases"].as_array().is_some_and(|cases|cases.iter().any(|case|
                        check.case == format!("{}/{}",cat["id"].as_str().unwrap_or(""),case["id"].as_str().unwrap_or(""))))));
                if !bound { errors.push(format!("{at}: frameChecks case {} is not declared",check.case)); }
            },
            Err(error) => errors.push(format!("{at}: {error}")),
        }
    }
    keys(object, &expected, &at, errors);
    let id = text(object, "id", &at, errors).to_string();
    if !id.is_empty() && !is_id(&id) {
        errors.push(format!("{at}: suite id {id:?} is not lowercase words joined by '-'"));
    }
    if at != format!("{id}.json") {
        errors.push(format!("{at}: the file must be named after the suite id, {id}.json"));
    }
    let title = text(object, "title", &at, errors).to_string();
    text(object, "area", &at, errors);
    text(object, "summary", &at, errors);
    let binary = text(object, "binary", &at, errors);
    let host_runner = (object.get("hostRunner") == Some(&Value::Bool(true))).then(|| binary.to_string());
    if host_runner.is_some() {
        if !matches!((id.as_str(), binary), ("server", "scripts/metal/server-suite") | ("gt710", "scripts/metal/gt710-suite")) {
            errors.push(format!("{at}: unrecognized host runner {binary:?}"));
        }
    } else if binary != format!("/sbin/suite-{id}") {
        errors.push(format!("{at}: binary is {binary:?}, expected \"/sbin/suite-{id}\""));
    }
    let mut categories = Vec::new();
    let mut host_categories = Vec::new();
    match object.get("categories") {
        Some(Value::Array(list)) if !list.is_empty() => {
            let mut category_ids = HashSet::new();
            for (c, value) in list.iter().enumerate() {
                let cat_at = format!("{at} categories[{c}]");
                // A host-run category is scored outside the guest suite.
                let host = value.get("hostRunner").is_some();
                let mut extra = vec!["cases"];
                if host { extra.push("hostRunner"); }
                if let Some(root) = value.get("root") {
                    extra.push("root");
                    if id != "filesystem" || root != "breenfs" || host {
                        errors.push(format!("{cat_at}: root must be breenfs on a filesystem guest category"));
                    }
                }
                let Some(category) = entry(value, &cat_at, &extra, errors) else { continue };
                if host {
                    if value.get("hostRunner") != Some(&Value::Bool(true)) {
                        errors.push(format!("{cat_at}: hostRunner is true when present"));
                    }
                    if host_runner.is_some() {
                        errors.push(format!("{cat_at}: a host-driven suite's categories are all host-run; hostRunner belongs to the suite"));
                    }
                    if value.get("cases").and_then(Value::as_array).is_none_or(|cases| cases.is_empty()) {
                        errors.push(format!("{cat_at}: a host-run category lists its cases"));
                    }
                    host_categories.push(category.id.clone());
                }
                if !category_ids.insert(category.id.clone()) {
                    errors.push(format!("{cat_at}: category id {:?} appears twice", category.id));
                }
                let mut cases = Vec::new();
                // An empty list is a planned category: its cases arrive with the lane that implements it.
                match value.get("cases") {
                    Some(Value::Array(case_list)) => {
                        let mut case_ids = HashSet::new();
                        for (k, case_value) in case_list.iter().enumerate() {
                            let case_at = format!("{cat_at} cases[{k}]");
                            // Validate optional gallery prose without adding it to the scored Entry.
                            let mut extra: Vec<&str> = ["expect", "expectEnd"].into_iter()
                                .filter(|key| case_value.get(*key).is_some()).collect();
                            for key in &extra {
                                if !case_value[*key].as_str().is_some_and(|text| !text.trim().is_empty() && text.chars().count() <= 300) {
                                    errors.push(format!("{case_at}: {key} must be non-empty text of at most 300 characters"));
                                }
                            }
                            if let Some(collects) = case_value.get("collects") {
                                extra.push("collects");
                                if collects != &Value::Bool(true) {
                                    errors.push(format!("{case_at}: collects is true when present"));
                                }
                            }
                            if case_value.get("targets").is_some() {
                                extra.push("targets");
                            }
                            if let Some(mut case) = entry(case_value, &case_at, &extra, errors) {
                                if let Some(targets) = case_value.get("targets") {
                                    match targets.as_array() {
                                        Some(list) if !list.is_empty() && list.iter().enumerate().all(|(index, target)|
                                            matches!(target.as_str(), Some("aarch64" | "x86_64"))
                                                && !list[..index].contains(target)) => {
                                            // Both supported targets are equivalent to an unscoped guest case.
                                            if list.len() == 1 {
                                                case.targets = list.iter().map(|target| target.as_str().unwrap().to_string()).collect();
                                            }
                                        }
                                        _ => errors.push(format!("{case_at}: targets must list unique supported architectures")),
                                    }
                                }
                                let key = format!("{}/{}", category.id, case.id);
                                case.checks = frame_checks.iter().filter(|(c, _)| *c == key)
                                    .map(|(_, check)| check.clone()).collect();
                                if !case_ids.insert(case.id.clone()) {
                                    errors.push(format!("{case_at}: case id {:?} appears twice in {:?}", case.id, category.id));
                                }
                                cases.push(case);
                            }
                        }
                    }
                    _ => errors.push(format!("{cat_at}: \"cases\" must be an array")),
                }
                categories.push(Category { entry: category, cases });
            }
        }
        _ => errors.push(format!("{at}: \"categories\" must be a non-empty array")),
    }
    Some(Manifest { id, title, categories, host_runner, host_categories })
}

/// Why a suite source's table could not be read.
fn table_error(what: &str) -> String {
    format!(
        "{what}; a suite's source must run its table from main as `NAME.run()` and declare it as \
         `static NAME: Suite = suite(\"id\", \"Title\", &[category(\"id\", \"Title\", &[case(\"id\", \"Title\", function), ...]), ...])`, \
         optionally followed by `.case_limit_ms(N)`, `.gui()`, `.defer_display()`, `.with_setup(callback)` or \
         `.with_teardown(callback)`, each category optionally followed by `.idle_before(N)` or gated by a target_arch cfg"
    )
}

/// Whether `attrs` holds anything but doc comments (a `cfg` could drop the item).
fn has_attributes(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| !attr.path().is_ident("doc"))
}

/// The call `name(args...)` that `expr` is, with its arguments.
fn call<'a>(expr: &'a syn::Expr, name: &str) -> Result<Vec<&'a syn::Expr>, String> {
    let (args, attrs) = call_with_attrs(expr, name)?;
    if !attrs.is_empty() {
        return Err(table_error(&format!("expected a call to {name}(...) without attributes")));
    }
    Ok(args)
}

fn call_with_attrs<'a>(expr: &'a syn::Expr, name: &str)
    -> Result<(Vec<&'a syn::Expr>, &'a [syn::Attribute]), String>
{
    let syn::Expr::Call(call) = expr else {
        return Err(table_error(&format!("expected a call to {name}(...)")));
    };
    let syn::Expr::Path(path) = &*call.func else {
        return Err(table_error(&format!("expected a call to {name}(...)")));
    };
    if path.path.segments.last().map(|segment| segment.ident.to_string()) != Some(name.to_string()) {
        return Err(table_error(&format!("expected a call to {name}(...)")));
    }
    Ok((call.args.iter().collect(), &call.attrs))
}

/// The string literal `expr` is.
fn string(expr: &syn::Expr) -> Result<String, String> {
    match expr {
        syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(text), attrs }) if attrs.is_empty() => Ok(text.value()),
        _ => Err(table_error("expected a string literal")),
    }
}

/// The elements of `&[a, b, ...]`.
fn slice(expr: &syn::Expr) -> Result<Vec<&syn::Expr>, String> {
    if let syn::Expr::Reference(reference) = expr {
        if let syn::Expr::Array(array) = &*reference.expr {
            if reference.attrs.is_empty() && array.attrs.is_empty() && reference.mutability.is_none() {
                return Ok(array.elems.iter().collect());
            }
        }
    }
    Err(table_error("expected a slice literal &[...]"))
}

/// An `(id, title)` pair from a call's first two arguments.
fn id_and_title(args: &[&syn::Expr], name: &str, arity: usize) -> Result<Entry, String> {
    if args.len() != arity {
        return Err(table_error(&format!("{name}(...) takes {arity} arguments")));
    }
    Ok(Entry { id: string(args[0])?, title: string(args[1])?, ..Entry::default() })
}

/// Setup may prepare cases, but cannot print or bypass the suite runner.
/// Follow local functions (including callbacks) so a helper cannot hide output
/// or process termination. Returns and `?` in helpers return to their caller;
/// either in main would instead bypass the runner.
struct SetupCheck<'a> {
    file: &'a syn::File,
    active: HashSet<String>,
    errors: Vec<String>,
    in_main: bool,
}
impl<'ast> syn::visit::Visit<'ast> for SetupCheck<'ast> {
    fn visit_expr(&mut self, expr: &'ast syn::Expr) {
        if self.in_main && matches!(expr, syn::Expr::Return(_) | syn::Expr::Try(_)) {
            self.errors.push("setup can return before SUITE.run()".into());
        }
        if let syn::Expr::Call(call) = expr {
            if matches!(&*call.func, syn::Expr::Path(p) if p.path.is_ident("sc"))
                && !matches!(call.args.first(), Some(syn::Expr::Path(p)) if
                    p.path.segments.last().is_some_and(|s| s.ident == "CLOCK_GETTIME" || s.ident == "NANOSLEEP"))
            {
                self.errors.push("setup syscall is not proven silent and non-exiting".into());
            }
        }
        if let syn::Expr::MethodCall(call) = expr {
            if call.method == "unwrap" || call.method == "expect" {
                self.errors.push("setup can panic".into());
            }
            if call.method == "setup" {
                self.errors.push("reported setup must be called on the suite table from main".into());
            }
        }
        syn::visit::visit_expr(self, expr);
    }
    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        let name = mac.path.segments.last().unwrap().ident.to_string();
        // The networking setup reads monotonic time and sleeps through sc().
        // Its one-instruction syscall assembly is silent and returns; calls
        // from setup are limited below to those two non-exiting syscalls.
        let syscall = name == "asm"
            && mac.tokens.to_string().starts_with("\"syscall\" ,")
            && !mac.tokens.to_string().contains("noreturn");
        if name != "format" && !syscall {
            self.errors.push(format!("setup macro {name} is not proven silent and non-exiting"));
        }
    }
    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        let name = path.path.segments.last().unwrap().ident.to_string();
        if ["exit", "abort", "_exit", "panic", "print", "println", "eprint", "eprintln"].contains(&name.as_str()) {
            self.errors.push(format!("setup calls {name}"));
        }
        if self.active.insert(name.clone()) {
            if let Some(function) = self.file.items.iter().find_map(|item| match item {
                syn::Item::Fn(f) if f.sig.ident == name => Some(f), _ => None,
            }) {
                let in_main = self.in_main;
                self.in_main = false;
                self.visit_block(&function.block);
                self.in_main = in_main;
            }
            self.active.remove(&name);
        }
    }
}

fn observer_method(method: &syn::ExprMethodCall) -> bool {
    matches!(method.method.to_string().as_str(), "with_case_observer" | "with_judged_observer" | "with_finalizer")
        && matches!(method.args.first(), Some(syn::Expr::Path(path)) if path.qself.is_none())
        && method.args.len() == 1 && method.attrs.is_empty() && method.turbofish.is_none()
}

/// Recognize a target-specific decorator only if both arms return its input table.
fn native_suite_argument<'a>(call: &'a syn::ExprCall, file: &syn::File) -> Option<&'a syn::Expr> {
    let syn::Expr::Path(path) = &*call.func else { return None };
    let name = path.path.get_ident()?;
    let wrapper = file.items.iter().find_map(|item| match item {
        syn::Item::Fn(function) if function.sig.ident == *name => Some(function),
        _ => None,
    })?;
    if call.args.len() != 1 || wrapper.sig.constness.is_none() || !wrapper.attrs.is_empty() {
        return None;
    }
    if wrapper.sig.inputs.len() != 1 { return None; }
    let syn::FnArg::Typed(parameter) = wrapper.sig.inputs.first()? else { return None };
    let syn::Pat::Ident(parameter) = &*parameter.pat else { return None };
    let [syn::Stmt::Expr(syn::Expr::Block(native), None), syn::Stmt::Expr(syn::Expr::Block(other), None)] =
        wrapper.block.stmts.as_slice() else { return None };
    let [native_cfg] = native.attrs.as_slice() else { return None };
    let [other_cfg] = other.attrs.as_slice() else { return None };
    use quote::ToTokens;
    let expected_native: syn::Attribute = syn::parse_quote!(#[cfg(target_arch = "x86_64")]);
    let expected_other: syn::Attribute = syn::parse_quote!(#[cfg(not(target_arch = "x86_64"))]);
    if native_cfg.to_token_stream().to_string() != expected_native.to_token_stream().to_string()
        || other_cfg.to_token_stream().to_string() != expected_other.to_token_stream().to_string() {
        return None;
    }
    let [syn::Stmt::Expr(decorated, None)] = native.block.stmts.as_slice() else { return None };
    let mut decorated = decorated;
    while let syn::Expr::MethodCall(method) = decorated {
        if !observer_method(method) { return None; }
        decorated = &method.receiver;
    }
    let [syn::Stmt::Expr(fallback, None)] = other.block.stmts.as_slice() else { return None };
    let table = |expr: &syn::Expr| matches!(expr, syn::Expr::Path(path) if path.path.is_ident(&parameter.ident));
    if !table(decorated) || !table(fallback) { return None; }
    call.args.first()
}

/// The suite id, title and categories in the table the suite's `main` runs:
/// `main` must be `NAME.run()`, and `static NAME: Suite` is read from the parsed
/// source, so comments, disabled code and calls outside the table play no part.
fn source_suite(source: &str) -> Result<(Entry, Vec<Category>), String> {
    source_suite_files(&[(String::new(), source.to_string())])
}

/// As `source_suite`, for a suite whose crate root is `files[0]` (module path "") and whose
/// other files are its modules, by module path ("raster", "window_cases::windows"). A
/// category's cases may be a slice literal, a path `module::NAME` to a
/// `const NAME: &[Case] = &[...]` in that module or one below it, or `&NAME` for a
/// `static NAME: [Case; total(PARTS)] = join(PARTS)` whose `const PARTS: &[&[Case]]` lists
/// such paths, joined in order.
fn source_suite_files(files: &[(String, String)]) -> Result<(Entry, Vec<Category>), String> {
    // The filesystem runner has two root-dependent views of the same table.
    // Compare the complete function as Rust tokens so comments and formatting
    // do not affect the guard. Deferring the VT display must keep the full table.
    const ROOT_MAIN: &str = r#"fn main() {
    let root = match filesystem_root::declared() {
        Ok(root) => root,
        Err(error) => { println!("SUITE filesystem ERROR {error}"); std::process::exit(1); }
    };
    println!("SUITE filesystem ROOT {}", root.name());
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let selected = match args.as_slice() {
        [flag, name] if flag == "--case" => Some(name.as_str()),
        [flag, name, hostkeys, _] if flag == "--case" && hostkeys == "--hostkeys" => Some(name.as_str()),
        _ => None,
    };
    if selected == Some("power-cut/recovery") {
        if let Err(error) = power_cut_recovery() {
            println!("SUITE filesystem ERROR power-cut/recovery: {error:?}");
            std::process::exit(1);
        }
        return;
    }
    let writer_selected = selected == Some("power-cut/writer");
    if writer_selected {
        if let Err(error) = power_cut_writer(root) {
            println!("SUITE filesystem ERROR power-cut/writer: {error:?}");
            std::process::exit(1);
        }
        return;
    }
    if root == filesystem_root::RootFs::Breenfs {
        if matches!(selected, None | Some("breenfs-console" | "test-root" | "test-root/vt-lock")) {
            suite(SUITE.id, SUITE.title, SUITE.categories).defer_display().run();
        } else {
            SUITE.run();
        }
    }
    suite(SUITE.id, SUITE.title, &SUITE.categories[..SUITE.categories.len() - 1]).run()
}"#;
    let mut parsed = Vec::new();
    for (module, text) in files {
        let file = syn::parse_file(text).map_err(|error| format!("{module:?} does not parse as Rust: {error}"))?;
        parsed.push((module.clone(), file));
    }
    let file = &parsed[0].1;
    let main = file
        .items
        .iter()
        .find_map(|item| match item {
            syn::Item::Fn(function) if function.sig.ident == "main" => Some(function),
            _ => None,
        })
        .ok_or_else(|| table_error("no fn main"))?;
    use quote::ToTokens;
    let normalized;
    let main = if files[0].1.contains("filesystem_root") && main.to_token_stream().to_string()
        == syn::parse_str::<syn::ItemFn>(ROOT_MAIN).unwrap().to_token_stream().to_string() {
        normalized = syn::parse_quote!(fn main() { SUITE.run() });
        &normalized
    } else { main };
    let run_target = match main.block.stmts.last() {
        Some(syn::Stmt::Expr(syn::Expr::MethodCall(method), _)) if method.method == "run" && method.args.is_empty() => {
            match &*method.receiver {
                syn::Expr::Path(path) if path.path.get_ident().is_some() => path.path.get_ident().cloned(),
                syn::Expr::MethodCall(upload) if upload.method == "with_evidence_upload"
                    && upload.args.is_empty() && upload.attrs.is_empty() && upload.turbofish.is_none() => {
                    match &*upload.receiver {
                        syn::Expr::Path(path) if path.path.get_ident().is_some() => path.path.get_ident().cloned(),
                        _ => None,
                    }
                }
                _ => None,
            }
        }
        _ => None,
    };
    let mut setup = SetupCheck { file: &file, active: HashSet::new(), errors: Vec::new(), in_main: true };
    for stmt in main.block.stmts.iter().take(main.block.stmts.len().saturating_sub(1)) {
        if let syn::Stmt::Expr(syn::Expr::MethodCall(method), Some(_)) = stmt {
            if method.method == "setup" && method.attrs.is_empty() && method.turbofish.is_none()
                && matches!(&*method.receiver, syn::Expr::Path(path) if path.path.get_ident() == run_target.as_ref())
                && run_target.is_some() && method.args.len() == 1 {
                let argument = &method.args[0];
                if matches!(argument, syn::Expr::Path(path) if path.path.get_ident().is_some_and(|name|
                    file.items.iter().any(|item| matches!(item, syn::Item::Fn(f) if f.sig.ident == *name))))
                    || matches!(argument, syn::Expr::Closure(_)) {
                    setup.in_main = false;
                    syn::visit::Visit::visit_expr(&mut setup, argument);
                    setup.in_main = true;
                    continue;
                }
            }
        }
        syn::visit::Visit::visit_stmt(&mut setup, stmt);
    }
    if !setup.errors.is_empty() { return Err(table_error(&setup.errors.join("; "))); }
    let name = run_target.ok_or_else(|| table_error("fn main is not `NAME.run()`"))?;
    if has_attributes(&main.attrs) {
        return Err(table_error("fn main has attributes"));
    }
    let table = file
        .items
        .iter()
        .find_map(|item| match item {
            syn::Item::Static(item) if item.ident == name => Some(item),
            _ => None,
        })
        .ok_or_else(|| table_error(&format!("no static {name}")))?;
    if has_attributes(&table.attrs) {
        return Err(table_error(&format!("static {name} has attributes")));
    }
    let mut expr = &*table.expr;
    if let syn::Expr::Call(call) = expr {
        if let Some(argument) = native_suite_argument(call, file) { expr = argument; }
    }
    // Builder flags that leave the table as it is: a case time limit, `gui` (the suite's
    // cases never skip, `gui_suites_never_skip`), `defer_display` and lifecycle callbacks.
    // claim-lint:ok: tests/suite_manifests.rs gui_suites_never_skip enforces the no-skip rule.
    while let syn::Expr::MethodCall(method) = expr {
        let arity = match method.method.to_string().as_str() {
            "case_limit_ms" => 1,
            "gui" | "defer_display" => 0,
            "with_setup" | "with_teardown" if method.turbofish.is_none()
                && matches!(method.args.first(), Some(syn::Expr::Path(path))
                    if path.qself.is_none() && path.attrs.is_empty()) => 1,
            _ if observer_method(method) => 1,
            _ => usize::MAX,
        };
        if method.args.len() != arity || !method.attrs.is_empty() {
            return Err(table_error(&format!("unexpected method .{}(...)", method.method)));
        }
        expr = &method.receiver;
    }
    let suite_args = call(expr, "suite")?;
    let suite = id_and_title(&suite_args, "suite", 3)?;
    let mut categories = Vec::new();
    for category_expr in slice(suite_args[2])? {
        let mut category_expr = category_expr;
        if let syn::Expr::MethodCall(method) = category_expr {
            if method.method != "idle_before" || method.args.len() != 1 || !method.attrs.is_empty() {
                return Err(table_error(&format!("unexpected method .{}(...)", method.method)));
            }
            category_expr = &method.receiver;
        }
        let (args, attrs) = call_with_attrs(category_expr, "category")?;
        let entry = id_and_title(&args, "category", 3)?;
        let mut cases = case_table(args[2], "", &parsed, 0)?;
        match attrs {
            [] => {}
            [attr] if attr.path().is_ident("cfg") => {
                let arch = attr.parse_args::<syn::MetaNameValue>().ok()
                    .filter(|meta| meta.path.is_ident("target_arch"))
                    .and_then(|meta| string(&meta.value).ok())
                    .filter(|arch| matches!(arch.as_str(), "aarch64" | "x86_64"))
                    .ok_or_else(|| table_error("expected cfg(target_arch = \"...\") on category"))?;
                for case in &mut cases {
                    case.targets.push(arch.clone());
                }
            }
            _ => return Err(table_error("unexpected attributes on category")),
        }
        categories.push(Category { entry, cases });
    }
    Ok((suite, categories))
}

/// One case of a table: `case("id", "Title", f)`, or the breengel suite's
/// `pictured!("id", "Title", f)`, which expands to a `case` with the same id and title whose
/// body hands the case's judged frame to the runner.
fn case_entry(expr: &syn::Expr) -> Result<Entry, String> {
    // The declaration is `case(...)` then, each optional and at most once in this order,
    // `.session(libuitest::supervisor::serve)`, `.checks(&["name", ...])` and `.collects()`.
    // Collection is an optional, argument-free flag after the declared checks.
    let expr = if let syn::Expr::MethodCall(method) = expr {
        if method.method == "collects" {
            if !method.args.is_empty() || !method.attrs.is_empty() || method.turbofish.is_some() {
                return Err(table_error("collects takes no arguments"));
            }
            &*method.receiver
        } else { expr }
    } else { expr };
    // Declared frame checks: a literal list of unique names, kept for comparison with the
    // manifest's frameChecks so neither side can add or drop one.
    let mut checks = Vec::new();
    let expr = if let syn::Expr::MethodCall(method) = expr {
        if method.method == "checks" {
            if method.args.len() != 1 || !method.attrs.is_empty() || method.turbofish.is_some() {
                return Err(table_error("checks takes one slice literal of check names"));
            }
            for name in slice(&method.args[0])? {
                let name = string(name)?;
                if !is_id(&name) || checks.contains(&name) {
                    return Err(table_error(&format!("check name {name:?} is not a unique id")));
                }
                checks.push(name);
            }
            if checks.is_empty() {
                return Err(table_error("checks declares no check"));
            }
            &*method.receiver
        } else { expr }
    } else { expr };
    // E22 section 10.1: this declaration adds a sibling supervisor, without
    // changing which case the runner executes. Admit only the shared callback.
    let expr = if let syn::Expr::MethodCall(method) = expr {
        if method.method != "session" || method.args.len() != 1 || !method.attrs.is_empty() {
            return Err(table_error("unexpected case method"));
        }
        let syn::Expr::Path(callback) = &method.args[0] else { return Err(table_error("session callback is not a path")); };
        let path: Vec<_> = callback.path.segments.iter().map(|s| s.ident.to_string()).collect();
        if !callback.attrs.is_empty() || callback.qself.is_some() || callback.path.leading_colon.is_some()
            || path != ["libuitest", "supervisor", "serve"]
            || callback.path.segments.iter().any(|s| !matches!(s.arguments, syn::PathArguments::None)) {
            return Err(table_error("session callback must be libuitest::supervisor::serve"));
        }
        &*method.receiver
    } else { expr };
    if let syn::Expr::Macro(mac) = expr {
        if mac.attrs.is_empty() && mac.mac.path.is_ident("pictured") {
            let args = mac
                .mac
                .parse_body_with(syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated)
                .map_err(|error| table_error(&format!("pictured!(...) does not parse: {error}")))?;
            let args: Vec<&syn::Expr> = args.iter().collect();
            return Ok(Entry { checks, ..id_and_title(&args, "pictured!", 3)? });
        }
    }
    let case_args = call(expr, "case")?;
    Ok(Entry { checks, ..id_and_title(&case_args, "case", 3)? })
}

/// The cases of a category's table expression, read in module `module`.
fn case_table(expr: &syn::Expr, module: &str, parsed: &[(String, syn::File)], depth: usize) -> Result<Vec<Entry>, String> {
    if depth > 4 {
        return Err(table_error("case tables nest too deeply"));
    }
    if let Ok(elems) = slice(expr) {
        let mut cases = Vec::new();
        for case_expr in elems {
            cases.push(case_entry(case_expr)?);
        }
        return Ok(cases);
    }
    if let syn::Expr::Path(path) = expr {
        let segments: Vec<String> = path.path.segments.iter().map(|segment| segment.ident.to_string()).collect();
        if path.attrs.is_empty() && path.qself.is_none() && segments.len() >= 2 {
            let (name, inner) = segments.split_last().unwrap();
            let target = join_module(module, &inner.join("::"));
            let (found, item) = module_item(parsed, &target, name, true)?;
            return case_table(item, &found, parsed, depth + 1);
        }
    }
    if let syn::Expr::Reference(reference) = expr {
        if let syn::Expr::Path(path) = &*reference.expr {
            if let Some(name) = path.path.get_ident() {
                let (_, item) = module_item(parsed, module, &name.to_string(), false)?;
                let args = call(item, "join")?;
                let [syn::Expr::Path(parts)] = args.as_slice() else {
                    return Err(table_error(&format!("static {name} is not join(PARTS)")));
                };
                let parts = parts.path.get_ident().ok_or_else(|| table_error("join takes a const name"))?;
                let (_, list) = module_item(parsed, module, &parts.to_string(), true)?;
                let mut cases = Vec::new();
                for part in slice(list)? {
                    cases.extend(case_table(part, module, parsed, depth + 1)?);
                }
                return Ok(cases);
            }
        }
    }
    Err(table_error("expected a slice literal &[...], a path to a case table, or &NAME for a joined table"))
}

/// `inner` (a relative module path) under `module`.
fn join_module(module: &str, inner: &str) -> String {
    match (module.is_empty(), inner.strip_prefix("crate::").or(if inner == "crate" { Some("") } else { None })) {
        (_, Some(rooted)) => rooted.to_string(),
        (true, None) => inner.to_string(),
        (false, None) => format!("{module}::{inner}"),
    }
}

/// The value of the `const` (or, with `constant` false, `static`) item `name` in module
/// `module` or, for a const, in a module below it (a table re-exported by `use`). The item
/// must be unique and carry no attributes.
fn module_item<'a>(parsed: &'a [(String, syn::File)], module: &str, name: &str, constant: bool)
    -> Result<(String, &'a syn::Expr), String> {
    let below = format!("{module}::");
    let mut found = Vec::new();
    for (path, file) in parsed {
        if !(path == module || (constant && path.starts_with(&below))) {
            continue;
        }
        for item in &file.items {
            let (ident, attrs, expr) = match item {
                syn::Item::Const(item) if constant => (&item.ident, &item.attrs, &item.expr),
                syn::Item::Static(item) if !constant => (&item.ident, &item.attrs, &item.expr),
                _ => continue,
            };
            if ident == name {
                if has_attributes(attrs) {
                    return Err(table_error(&format!("{name} in {path:?} has attributes")));
                }
                found.push((path.clone(), &**expr));
            }
        }
    }
    match found.len() {
        1 => Ok(found.pop().unwrap()),
        0 => Err(table_error(&format!("no {} {name} in module {module:?}", if constant { "const" } else { "static" }))),
        _ => Err(table_error(&format!("{name} is defined more than once under module {module:?}"))),
    }
}

/// A suite's source files: `src/suite_<module>.rs` alone, or the directory
/// `src/suite_<module>/` with `main.rs` as the crate root followed by every other `.rs`
/// file in it, by module path. Returns the root's path relative to `root` and the files.
fn suite_files(root: &Path, module: &str) -> Option<(String, Vec<(String, String)>)> {
    let single = format!("userspace/programs/src/suite_{module}.rs");
    if let Ok(text) = fs::read_to_string(root.join(&single)) {
        return Some((single, vec![(String::new(), text)]));
    }
    let dir = format!("userspace/programs/src/suite_{module}");
    let main = fs::read_to_string(root.join(&dir).join("main.rs")).ok()?;
    let mut files = vec![(String::new(), main)];
    module_files(&root.join(&dir), "", &mut files);
    Some((format!("{dir}/main.rs"), files))
}

fn module_files(dir: &Path, prefix: &str, files: &mut Vec<(String, String)>) {
    let mut paths: Vec<PathBuf> = fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().path()).collect();
    paths.sort();
    for path in paths {
        let name = path.file_stem().unwrap().to_string_lossy().to_string();
        let module = if prefix.is_empty() { name.clone() } else { format!("{prefix}::{name}") };
        if path.is_dir() {
            if let Ok(text) = fs::read_to_string(path.join("mod.rs")) {
                files.push((module.clone(), text));
            }
            module_files(&path, &module, files);
        } else if path.extension().is_some_and(|ext| ext == "rs") && name != "mod" && !(prefix.is_empty() && name == "main") {
            files.push((module, fs::read_to_string(&path).unwrap()));
        }
    }
}

/// Every source file of the suite `id`, concatenated, for token scans.
fn suite_text(root: &Path, id: &str) -> Option<String> {
    suite_files(root, &id.replace('-', "_")).map(|(_, files)| files.into_iter().map(|(_, text)| text).collect::<Vec<_>>().join("\n"))
}

/// The `[[bin]]` tables in a Cargo.toml, as (name, path).
fn cargo_bins(cargo_toml: &str) -> Vec<(String, String)> {
    let mut bins = Vec::new();
    let mut current: Option<(Option<String>, Option<String>)> = None;
    let value = |line: &str, key: &str| {
        let (k, v) = line.split_once('=')?;
        (k.trim() == key).then(|| v.trim().trim_matches('"').to_string())
    };
    for line in cargo_toml.lines().map(|line| line.split('#').next().unwrap_or("").trim()) {
        if line.starts_with('[') {
            if let Some((Some(name), Some(path))) = current.take() {
                bins.push((name, path));
            }
            if line == "[[bin]]" {
                current = Some((None, None));
            }
        } else if let Some((name, path)) = current.as_mut() {
            if let Some(found) = value(line, "name") {
                *name = Some(found);
            } else if let Some(found) = value(line, "path") {
                *path = Some(found);
            }
        }
    }
    if let Some((Some(name), Some(path))) = current {
        bins.push((name, path));
    }
    bins
}

/// The entries of build.sh's `STD_BINARIES=( ... )` array, unquoted.
fn std_binaries(build_sh: &str) -> Vec<String> {
    build_sh
        .lines()
        .skip_while(|line| line.trim() != "STD_BINARIES=(")
        .skip(1)
        .take_while(|line| line.trim() != ")")
        .map(|line| line.split('#').next().unwrap_or("").trim())
        .flat_map(|line| line.split_whitespace())
        .map(|entry| entry.trim_matches('"').to_string())
        .collect()
}

fn describe(categories: &[Category]) -> String {
    categories
        .iter()
        .map(|category| {
            let cases: Vec<String> =
                category.cases.iter().map(|case| if case.checks.is_empty() {
                    format!("    {} | {}", case.id, case.title)
                } else {
                    format!("    {} | {} | checks {}", case.id, case.title, case.checks.join(","))
                }).collect();
            format!("  {} | {}\n{}", category.entry.id, category.entry.title, cases.join("\n"))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

struct SuiteBuilds {
    ordinary: Vec<String>,
    hosted: HashSet<String>,
    staged: HashSet<String>,
}

impl SuiteBuilds {
    fn read(root: &Path) -> Self {
        let build = fs::read_to_string(root.join("userspace/programs/build.sh")).unwrap();
        let metal = fs::read_to_string(root.join("scripts/metal/metal-build")).unwrap();
        let stage = fs::read_to_string(root.join("scripts/rust_host_stage.py")).unwrap();
        let ordinary = std_binaries(&build);
        assert!(!ordinary.is_empty(), "no STD_BINARIES=( ... ) array in userspace/programs/build.sh");

        // These literal install destinations are in the selected staging paths.
        // The default build also installs rust-host, whose stager uses SUITE_PATH.
        let is_code = |line: &&str| !line.trim_start().starts_with('#');
        let staged: HashSet<String> = stage.lines()
            .filter(is_code)
            .filter_map(|line| {
                let (_, rest) = line.split_once("'/sbin/suite-")?;
                let (id, _) = rest.split_once("',")?;
                is_id(id).then(|| format!("suite-{id}"))
            })
            .collect();
        let metal = metal.lines().filter(is_code).flat_map(str::split_whitespace)
            .collect::<Vec<_>>().join(" ");
        let hosted = staged.iter().filter(|entry| {
            if entry.as_str() == "suite-dynamic" {
                let call = r#""$SCRIPT_DIR/build.sh" --arch "$ARCH" --hosted-bin suite-dynamic --features dynamic"#;
                return build.lines().any(|line| line.trim() == call);
            }
            let shell_call = format!("--hosted-bin {entry} --features ");
            let metal_call = format!("'--hosted-bin', '{entry}', '--features',");
            let assignment = format!("HOSTED_BIN=\"{entry}\"");
            metal.contains(&metal_call) || build.lines().filter(is_code).any(|line| {
                line.contains(&shell_call) || line.trim() == assignment
            })
        }).cloned().collect();
        Self { ordinary, hosted, staged }
    }
}

fn suite_build_error(id: &str, builds: &SuiteBuilds) -> Option<String> {
    let entry = format!("suite-{id}");
    let ordinary = builds.ordinary.iter()
        .any(|listed| *listed == entry || *listed == format!("{entry}:{entry}"));
    if builds.staged.contains(&entry) {
        if ordinary || !builds.hosted.contains(&entry) {
            return Some(format!("{id}: {entry} must use the opt-in hosted build outside STD_BINARIES"));
        }
    } else if !ordinary {
        return Some(format!("{id}: \"{entry}\" is not in STD_BINARIES in userspace/programs/build.sh"));
    }
    None
}

fn missing_suite_manifest(name: &str, manifest_ids: &HashSet<String>) -> Option<String> {
    let id = name.strip_prefix("suite-")?;
    (!manifest_ids.contains(id))
        .then(|| format!("Cargo binary {name} has no manifest docs/suites/{id}.json"))
}

#[test]
fn hosted_suite_builds_are_registered() {
    let builds = SuiteBuilds::read(&repo_root());
    let errors: Vec<_> = ["dynamic", "rustc", "rust-link", "cargo", "d1", "self-host"]
        .into_iter()
        .filter_map(|id| suite_build_error(id, &builds))
        .collect();
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

#[test]
fn ordinary_suite_without_manifest_is_rejected() {
    let manifests = HashSet::from(["threads".to_string()]);
    assert_eq!(
        missing_suite_manifest("suite-time", &manifests).as_deref(),
        Some("Cargo binary suite-time has no manifest docs/suites/time.json"),
    );
}

#[test]
fn suite_manifests_match_their_binaries() {
    let root = repo_root();
    let bins = cargo_bins(&fs::read_to_string(root.join("userspace/programs/Cargo.toml")).unwrap());
    let builds = SuiteBuilds::read(&root);
    let mut errors = Vec::new();
    let mut manifest_ids = HashSet::new();

    let mut paths: Vec<PathBuf> = fs::read_dir(root.join("docs/suites"))
        .expect("docs/suites exists")
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "no manifests in docs/suites");

    for path in &paths {
        let Some(manifest) = read_manifest(path, &mut errors) else { continue };
        if manifest.id.is_empty() {
            continue;
        }
        manifest_ids.insert(manifest.id.clone());
        let id = &manifest.id;
        let module = id.replace('-', "_");
        let source_rel = format!("userspace/programs/src/suite_{module}.rs");
        if manifest.is_skeleton() {
            // A suite with no cases cannot run, so it has no source, binary or install entry yet.
            if root.join(&source_rel).exists() || bins.iter().any(|(name, _)| *name == format!("suite-{id}")) {
                errors.push(format!("{id}: each category is planned, but {source_rel} or its binary exists; list its cases"));
            }
            continue;
        }
        if let Some(runner) = &manifest.host_runner {
            let checked = std::process::Command::new("python3").arg(root.join(runner))
                .arg("--check-manifest").arg(path).output().expect("host runner starts");
            if !checked.status.success() {
                errors.push(format!("{id}: host case table differs: {}", String::from_utf8_lossy(&checked.stderr)));
            }
            continue;
        }
        if !manifest.host_categories.is_empty() {
            for runner in category_host_runners(id) {
                let checked = std::process::Command::new("python3").arg(root.join(runner))
                    .arg("--check-manifest").arg(path).output().expect("host runner starts");
                if !checked.status.success() {
                    errors.push(format!("{id}: {runner} host-run category table differs: {}", String::from_utf8_lossy(&checked.stderr)));
                }
            }
        }
        let Some((source_rel, files)) = suite_files(&root, &module) else {
            errors.push(format!("{id}: no suite source at userspace/programs/src/suite_{module}.rs or suite_{module}/main.rs"));
            continue;
        };
        let bin = (format!("suite-{id}"), source_rel.trim_start_matches("userspace/programs/").to_string());
        if !bins.contains(&bin) {
            errors.push(format!(
                "{id}: userspace/programs/Cargo.toml has no [[bin]] name = {:?}, path = {:?}",
                bin.0, bin.1
            ));
        }
        if let Some(error) = suite_build_error(id, &builds) {
            errors.push(error);
        }

        let (suite, categories) = match source_suite_files(&files) {
            Ok(table) => table,
            Err(error) => {
                errors.push(format!("{id}: {source_rel}: {error}"));
                continue;
            }
        };
        if suite != (Entry { id: id.clone(), title: manifest.title.clone(), ..Entry::default() }) {
            errors.push(format!(
                "{id}: {source_rel} runs suite({:?}, {:?}); the manifest says suite({id:?}, {:?})",
                suite.id, suite.title, manifest.title
            ));
        }
        // The binary runs populated categories for incremental development. This is not
        // completion: suite-verdict.py blocks full-suite acceptance while any category
        // is planned; a milestone must have cases in each category it measures.
        let host_categories = manifest.host_categories;
        let populated: Vec<Category> = manifest.categories.into_iter()
            .filter(|category| !category.cases.is_empty() && !host_categories.contains(&category.entry.id))
            .collect();
        if categories != populated {
            errors.push(format!(
                "{id}: the categories and cases in {source_rel} differ from docs/suites/{id}.json\n\
                 binary:\n{}\nmanifest:\n{}",
                describe(&categories),
                describe(&populated)
            ));
        }
    }

    for (name, path) in &bins {
        // E22 22.1 section 7: the argv-built scoped fixture is not an effort suite.
        if name == "ui-runner-fixture_test" {
            assert_eq!(path, "src/suite_runner_fixture.rs");
            assert_scoped_runner_fixture(&root, &builds.ordinary);
            continue;
        }
        if let Some(error) = missing_suite_manifest(name, &manifest_ids) {
            errors.push(error);
        }
    }

    assert!(errors.is_empty(), "suite manifest problems:\n{}", errors.join("\n"));
}

// The plan's fixture-table exemption is exact and requires private installation.
fn assert_scoped_runner_fixture(root: &Path, binaries: &[String]) {
    assert!(binaries.iter().any(|b| b == "ui-runner-fixture_test"));
    let layout = fs::read_to_string(root.join("libs/libbreenix/src/layout.tsv")).unwrap();
    let rules: Vec<Vec<&str>> = layout.lines().map(|l| l.split_whitespace().collect())
        .filter(|r: &Vec<&str>| r.first() == Some(&"bin")).collect();
    assert!(rules.iter().any(|r| r == &["bin", "*_test", "usr/libexec/breenix", "0755", "0"]));
    assert!(!layout.contains("usr/local/test"));
    let runner = fs::read_to_string(root.join("userspace/programs/src/uitest_suite/runner.rs")).unwrap();
    assert!(runner.contains(r#"const FIXTURE: &[u8] = b"/usr/libexec/breenix/ui-runner-fixture_test\0";"#));
    let source = fs::read_to_string(root.join("userspace/programs/src/suite_runner_fixture.rs")).unwrap();
    assert!(source.contains("std::env::args()"));
    assert!(source.contains("match selected"));
    // Scoped modes keep 3 s; only app-death (SIGKILL, then collection) has 6 s (0fc12d5c),
    // and the config-isolation sequence has 6 s (2f556424). Pin both, and no other limit.
    let main_limit = ".case_limit_ms(if selected == \"app-death\" { 6000 } else { 3000 }).run()";
    let config_limit = ".case_limit_ms(6000).run()";
    assert_eq!(source.matches(main_limit).count(), 1, "scoped fixture limit changed");
    assert_eq!(source.matches(config_limit).count(), 1, "config sequence limit changed");
    assert_eq!(source.matches("case_limit_ms(").count(), 2, "unexpected case limit in the scoped fixture");
    assert!(source.contains(".gui()"));
}

#[test]
fn scoped_runner_fixture_has_private_installation() {
    let root = repo_root();
    let bins = std_binaries(&fs::read_to_string(root.join("userspace/programs/build.sh")).unwrap());
    let cargo = cargo_bins(&fs::read_to_string(root.join("userspace/programs/Cargo.toml")).unwrap());
    assert!(cargo.iter().any(|(name, path)| name == "ui-runner-fixture_test" && path == "src/suite_runner_fixture.rs"));
    assert_scoped_runner_fixture(&root, &bins);
}

/// The case ids in a libc-suite C source's `libc_cases[]` table, in order, from its
/// `{ "<id>", <function> },` rows up to the `{ 0, 0 }` that ends it.
fn c_case_table(source: &str) -> Result<Vec<String>, String> {
    let start = source.find("const struct libc_case libc_cases[] = {").ok_or("no libc_cases[] table")?;
    let mut ids = Vec::new();
    for line in source[start..].lines().skip(1) {
        let row = line.trim();
        if row == "{ 0, 0 }," {
            return Ok(ids);
        }
        let id = row.strip_prefix("{ \"").and_then(|rest| rest.split_once('"')).map(|(id, _)| id)
            .ok_or_else(|| format!("unexpected row {row:?} before {{ 0, 0 }}"))?;
        ids.push(id.to_string());
    }
    Err("the table has no { 0, 0 } row".to_string())
}

/// The libc suite runs each case of every category but busybox as the C function of the
/// same id in `userspace/libc-suite/<category>.c`; those tables list the manifest's cases.
#[test]
fn libc_c_case_tables_match_the_manifest() {
    let root = repo_root();
    let manifest: Value = serde_json::from_str(&fs::read_to_string(root.join("docs/suites/libc.json")).unwrap()).unwrap();
    let mut errors = Vec::new();
    for category in manifest["categories"].as_array().unwrap() {
        let id = category["id"].as_str().unwrap();
        if id == "busybox" {
            continue;
        }
        let want: Vec<String> = category["cases"].as_array().unwrap().iter()
            .map(|case| case["id"].as_str().unwrap().to_string()).collect();
        let rel = format!("userspace/libc-suite/{}.c", id.replace('-', "_"));
        match fs::read_to_string(root.join(&rel)).map_err(|e| e.to_string()).and_then(|s| c_case_table(&s)) {
            Ok(ids) if ids == want => {}
            Ok(ids) => errors.push(format!("{rel}: cases {ids:?}, manifest {want:?}")),
            Err(error) => errors.push(format!("{rel}: {error}")),
        }
    }
    assert!(errors.is_empty(), "libc C case tables differ from docs/suites/libc.json:\n{}", errors.join("\n"));
}

/// The host records scripts/sdk-suite.py writes (its `HOST_CASES`), in order.
fn sdk_harness_cases(source: &str) -> Vec<String> {
    let start = source.find("\nHOST_CASES = (\n").expect("scripts/sdk-suite.py has a HOST_CASES table");
    let body = &source[start..];
    let end = body.find("\n)\n").expect("HOST_CASES ends with a closing parenthesis");
    body[..end].split('\'').skip(1).step_by(2).map(String::from).collect()
}

/// The host records suite_sdk.rs reads: the cases whose function is `host_case`, and
/// every `category/case` string literal it names.
fn sdk_guest_reads(source: &str) -> Vec<String> {
    let mut reads = Vec::new();
    let mut category = String::new();
    for line in source.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("category(\"") {
            category = rest.split('"').next().unwrap_or("").to_string();
        } else if let (Some(rest), true) = (line.strip_prefix("case(\""), line.ends_with("host_case),")) {
            reads.push(format!("{category}/{}", rest.split('"').next().unwrap_or("")));
        }
    }
    fn literals(tokens: proc_macro2::TokenStream, out: &mut Vec<String>) {
        for token in tokens {
            match token {
                proc_macro2::TokenTree::Group(group) => literals(group.stream(), out),
                proc_macro2::TokenTree::Literal(literal) => {
                    let text = literal.to_string();
                    let Some(value) = text.strip_prefix('"').and_then(|t| t.strip_suffix('"')) else { continue };
                    let mut parts = value.split('/');
                    if let (Some(a), Some(b), None) = (parts.next(), parts.next(), parts.next()) {
                        if is_id(a) && is_id(b) {
                            out.push(value.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    literals(source.parse().expect("suite_sdk.rs tokenizes"), &mut reads);
    reads.sort();
    reads.dedup();
    reads
}

/// Every record the SDK harness writes names a case of docs/suites/sdk.json, and the
/// guest reads exactly the records the harness writes, so no host step goes unreported
/// and no guest case waits on a record nothing writes.
#[test]
fn sdk_host_records_match_the_manifest_and_the_guest() {
    let root = repo_root();
    let manifest: Value = serde_json::from_str(&fs::read_to_string(root.join("docs/suites/sdk.json")).unwrap()).unwrap();
    let mut ids = Vec::new();
    for category in manifest["categories"].as_array().unwrap() {
        for case in category["cases"].as_array().unwrap() {
            ids.push(format!("{}/{}", category["id"].as_str().unwrap(), case["id"].as_str().unwrap()));
        }
    }
    let mut written = sdk_harness_cases(&fs::read_to_string(root.join("scripts/sdk-suite.py")).unwrap());
    let unknown: Vec<&String> = written.iter().filter(|id| !ids.contains(id)).collect();
    assert!(unknown.is_empty(), "scripts/sdk-suite.py records cases docs/suites/sdk.json lacks: {unknown:?}");
    let in_order: Vec<&String> = ids.iter().filter(|id| written.contains(id)).collect();
    assert_eq!(written.iter().collect::<Vec<_>>(), in_order, "HOST_CASES is not in manifest order");
    written.sort();
    let read = sdk_guest_reads(&fs::read_to_string(root.join("userspace/programs/src/suite_sdk.rs")).unwrap());
    assert_eq!(read, written, "the records suite_sdk.rs reads differ from those scripts/sdk-suite.py writes");
}

#[test]
fn filesystem_read_cases_match_the_guest() {
    let root = repo_root();
    let manifest: Value = serde_json::from_str(
        &fs::read_to_string(root.join("docs/suites/filesystem.json")).unwrap()).unwrap();
    let read = manifest["categories"].as_array().unwrap().iter()
        .find(|category| category["id"] == "read").unwrap();
    let ids: Vec<_> = read["cases"].as_array().unwrap().iter()
        .map(|case| case["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["manifest-equal", "holes-and-tail", "readdir-resume", "read-only-refusals"]);
    let (_, categories) = source_suite(
        &fs::read_to_string(root.join("userspace/programs/src/suite_filesystem.rs")).unwrap()).unwrap();
    let guest = categories.iter().find(|category| category.entry.id == "read")
        .expect("guest runs the read category");
    assert_eq!(guest.entry.title, read["title"].as_str().unwrap());
    assert_eq!(guest.cases.iter().map(|case| (&*case.id, &*case.title)).collect::<Vec<_>>(),
        read["cases"].as_array().unwrap().iter()
            .map(|case| (case["id"].as_str().unwrap(), case["title"].as_str().unwrap())).collect::<Vec<_>>());
}

#[test]
fn filesystem_enospc_cases_match_the_guest() {
    let root = repo_root();
    let mut errors = Vec::new();
    let manifest = read_manifest(&root.join("docs/suites/filesystem.json"), &mut errors).unwrap();
    assert!(errors.is_empty(), "filesystem manifest: {errors:?}");
    let enospc = manifest.categories.iter().find(|category| category.entry.id == "enospc").unwrap();
    assert_eq!(enospc.cases.iter().map(|case| case.id.as_str()).collect::<Vec<_>>(),
        ["fill-enospc-unchanged", "delete-when-full", "bavail-excludes-reserve"]);
    let (_, categories) = source_suite(
        &fs::read_to_string(root.join("userspace/programs/src/suite_filesystem.rs")).unwrap()).unwrap();
    assert_eq!(categories.iter().find(|category| category.entry.id == "enospc"), Some(enospc));
}

#[test]
fn filesystem_test_root_case_matches_the_guest() {
    let root = repo_root();
    let value: Value = serde_json::from_str(&fs::read_to_string(root.join("docs/suites/filesystem.json")).unwrap()).unwrap();
    let category = value["categories"].as_array().unwrap().iter().find(|c| c["id"] == "test-root").unwrap();
    assert_eq!(category["root"], "breenfs");
    assert_eq!(category["cases"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect::<Vec<_>>(),
        ["root-is-breenfs", "mtime-ns", "keep-size", "punch-hole", "zero-range", "rmdir-loop",
         "vt-lock", "seek-holes", "xattr-root", "xattr-user", "noatime"]);
    let mut errors = Vec::new();
    let manifest = read_manifest(&root.join("docs/suites/filesystem.json"), &mut errors).unwrap();
    assert!(errors.is_empty(), "filesystem manifest: {errors:?}");
    let (_, guest) = source_suite(&fs::read_to_string(root.join("userspace/programs/src/suite_filesystem.rs")).unwrap()).unwrap();
    // Non-BreenFS roots omit exactly the last guest category.
    assert_eq!(guest.last(), manifest.categories.iter().find(|c| c.entry.id == "test-root"));
}

#[test]
fn filesystem_cases_match_the_guest() {
    let root = repo_root();
    let mut errors = Vec::new();
    let manifest = read_manifest(&root.join("docs/suites/filesystem.json"), &mut errors).unwrap();
    assert!(errors.is_empty(), "filesystem manifest: {errors:?}");
    let (_, categories) = source_suite(
        &fs::read_to_string(root.join("userspace/programs/src/suite_filesystem.rs")).unwrap()).unwrap();
    let host_categories = manifest.host_categories;
    let populated: Vec<_> = manifest.categories.into_iter()
        .filter(|category| !category.cases.is_empty() && !host_categories.contains(&category.entry.id))
        .collect();
    assert_eq!(categories, populated, "filesystem guest table differs from the manifest");
}

#[test]
fn filesystem_writer_dispatch_keeps_the_manifest_guard() {
    let source = fs::read_to_string(repo_root().join("userspace/programs/src/suite_filesystem.rs")).unwrap();
    source_suite(&source).expect("the selected writer leaves the guest table discoverable");
    let bypass = source.replace("if writer_selected {", "if true {");
    assert_ne!(bypass, source);
    assert!(source_suite(&bypass).is_err(), "an unconditional writer would hide the guest suite");
    let truncated = source.replace("SUITE.categories).defer_display()", "&[]).defer_display()");
    assert_ne!(truncated, source);
    assert!(source_suite(&truncated).is_err(), "the deferred display must run the full table");
}

#[test]
fn sdk_record_tables_are_read_exactly() {
    let harness = "X = 1\nHOST_CASES = (\n    'a/b', 'c/d',\n    'e/f',\n)\nY = ('g/h',)\n";
    assert_eq!(sdk_harness_cases(harness), ["a/b", "c/d", "e/f"]);
    let guest = "static S: Suite = suite(\"s\", \"S\", &[\n    category(\"one\", \"One\", &[\n        case(\"x\", \"X\", host_case),\n        case(\"y\", \"Y\", y),\n    ]),\n]);\nfn y() { host(\"two/z\"); let _ = \"not/a/record\"; let _ = \"Not/This\"; }\n";
    assert_eq!(sdk_guest_reads(guest), ["one/x", "two/z"]);
}

#[test]
fn planned_categories_have_empty_case_lists_only() {
    let dir = std::env::temp_dir().join(format!("suite-manifests-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let read = |categories: &str| {
        let path = dir.join("s.json");
        fs::write(&path, format!(r#"{{"id": "s", "title": "S", "area": "A", "summary": "S.", "binary": "/sbin/suite-s", "categories": {categories}}}"#)).unwrap();
        let mut errors = Vec::new();
        let manifest = read_manifest(&path, &mut errors);
        (manifest, errors)
    };
    let (manifest, errors) = read(r#"[{"id": "later", "title": "Later", "cases": []}]"#);
    assert!(errors.is_empty(), "{errors:?}");
    assert!(manifest.unwrap().is_skeleton());
    let (manifest, errors) = read(r#"[{"id": "now", "title": "Now", "cases": [{"id": "a", "title": "A"}]}, {"id": "later", "title": "Later", "cases": []}]"#);
    assert!(errors.is_empty(), "{errors:?}");
    assert!(!manifest.unwrap().is_skeleton());
    for bad in [r#"[{"id": "later", "title": "Later"}]"#, r#"[{"id": "later", "title": "Later", "cases": {}}]"#, "[]"] {
        assert!(!read(bad).1.is_empty(), "{bad}");
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn case_expect_is_optional_bounded_text_and_other_unknown_keys_are_refused() {
    let dir = std::env::temp_dir().join(format!("suite-expect-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let read = |extra: Value| {
        let mut case = serde_json::json!({"id": "a", "title": "A"});
        case.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let value = serde_json::json!({
            "id": "s", "title": "S", "area": "A", "summary": "S.",
            "binary": "/sbin/suite-s",
            "categories": [{"id": "now", "title": "Now", "cases": [case]}]
        });
        let path = dir.join("s.json");
        fs::write(&path, value.to_string()).unwrap();
        let mut errors = Vec::new();
        assert!(read_manifest(&path, &mut errors).is_some());
        errors
    };
    assert!(read(serde_json::json!({})).is_empty());
    let unknown = read(serde_json::json!({"foo": "ignored?"}));
    assert!(unknown.iter().any(|e| e.contains("unexpected key \"foo\"")), "{unknown:?}");
    for good in ["Green (#00FF00) square.".to_string(), "x".repeat(300), "é".repeat(300)] {
        let errors = read(serde_json::json!({"expect": good}));
        assert!(errors.is_empty(), "{errors:?}");
    }
    let unknown = read(serde_json::json!({"expect": "Green (#00FF00) square.", "foo": 1}));
    assert!(unknown.iter().any(|e| e.contains("unexpected key \"foo\"")), "{unknown:?}");
    for bad in [Value::Null, Value::Bool(true), serde_json::json!(42), serde_json::json!([]),
                serde_json::json!(""), serde_json::json!("   "), serde_json::json!("x".repeat(301)),
                serde_json::json!("é".repeat(301))] {
        let errors = read(serde_json::json!({"expect": bad}));
        assert!(!errors.is_empty(), "accepted {bad}");
    }
    assert!(read(serde_json::json!({"expectEnd": "A black end screen."})).is_empty());
    for bad in [Value::Null, serde_json::json!(""), serde_json::json!("x".repeat(301))] {
        let errors = read(serde_json::json!({"expectEnd": bad}));
        assert!(!errors.is_empty(), "accepted end description {bad}");
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn c_case_tables_are_read_exactly() {
    let table = "const struct libc_case libc_cases[] = {\n    { \"a-b\", a_b },\n    { \"c\", c },\n    { 0, 0 },\n};\n";
    assert_eq!(c_case_table(table).unwrap(), ["a-b", "c"]);
    assert!(c_case_table("const struct libc_case libc_cases[] = {\n    { \"a\", a },\n};\n").is_err());
    assert!(c_case_table("const struct libc_case libc_cases[] = {\n    /* x */\n    { 0, 0 },\n};\n").is_err());
}

#[test]
fn ids_are_lowercase_words_joined_by_dashes() {
    for good in ["smoke", "files-io", "ipc2", "a-b-c"] {
        assert!(is_id(good), "{good}");
    }
    assert!(is_id(&"x".repeat(80)));
    for bad in ["", "Files", "files_io", "files io", "-files", "files-", "a--b", "smoke\n"] {
        assert!(!is_id(bad), "{bad}");
    }
}

#[test]
fn the_table_main_runs_is_read() {
    let source = r#"
        use libbreenix::suite::{case, category, suite};
        // case("commented", "out", c)
        /* category("block", "Comment", &[case("x", "y", x)]) */
        static S: Suite = suite("demo", "Demo", &[
            category("one", "First \"quoted\"", &[
                case("a", "Case a", a),
                case(
                    "b",
                    "Case b",
                    b,
                ),
            ]),
            category("two", "Second", &[ case("c", "Case c", c) ]),
        ]).case_limit_ms(500).defer_display().with_setup(prepare).with_teardown(finish);
        static UNUSED: Suite = suite("other", "Other", &[category("x", "X", &[case("y", "Y", y)])]);
        fn not_a_case() { let _ = case("loose", "Loose", a); }
        fn prepare() {}
        fn finish() -> Result<(), String> { Ok(()) }
        fn main() { S.run() }
    "#;
    let (suite, categories) = source_suite(source).unwrap();
    assert_eq!(suite, Entry { id: "demo".to_string(), title: "Demo".to_string(), ..Entry::default() });
    let ids: Vec<(&str, &str, Vec<&str>)> = categories
        .iter()
        .map(|c| (c.entry.id.as_str(), c.entry.title.as_str(), c.cases.iter().map(|k| k.id.as_str()).collect()))
        .collect();
    assert_eq!(ids, [("one", "First \"quoted\"", vec!["a", "b"]), ("two", "Second", vec!["c"])]);
}

#[test]
fn tables_in_modules_are_read_and_joined_in_order() {
    let root = r#"
        mod a;
        mod b;
        const T_PARTS: &[&[Case]] = &[a::T, b::T, a::T_TAIL];
        static T: [Case; total(T_PARTS)] = join(T_PARTS);
        static S: Suite = suite("demo", "Demo", &[
            category("one", "One", a::ONE),
            category("two", "Two", &T),
            category("three", "Three", b::THREE),
        ]);
        fn main() { S.run() }
    "#;
    let a = r#"
        const ONE: &[Case] = &[case("x", "X", x)];
        const T: &[Case] = &[case("t1", "T1", t1)];
        const T_TAIL: &[Case] = &[case("t3", "T3", t3)];
    "#;
    let b = r#"mod c; pub(crate) use c::THREE; const T: &[Case] = &[case("t2", "T2", t2)];"#;
    let c = r#"const THREE: &[Case] = &[case("y", "Y", y), case("z", "Z", z)];"#;
    let files: Vec<(String, String)> = [("", root), ("a", a), ("b", b), ("b::c", c)]
        .iter().map(|(m, t)| (m.to_string(), t.to_string())).collect();
    let (_, categories) = source_suite_files(&files).unwrap();
    let ids: Vec<Vec<&str>> = categories.iter().map(|c| c.cases.iter().map(|k| k.id.as_str()).collect()).collect();
    assert_eq!(ids, [vec!["x"], vec!["t1", "t2", "t3"], vec!["y", "z"]]);
    for bad in [
        r#"const ONE: &[Case] = &[case("x", "X", x)]; #[cfg(any())] const T: &[Case] = &[]; const T_TAIL: &[Case] = &[];"#,
        r#"const T: &[Case] = &[]; const T_TAIL: &[Case] = &[];"#,
    ] {
        let mut broken = files.clone();
        broken[1].1 = bad.to_string();
        assert!(source_suite_files(&broken).is_err(), "{bad}");
    }
}

#[test]
fn tables_that_could_differ_from_what_runs_are_refused() {
    for source in [
        r#"#[cfg(any())] static S: Suite = suite("d", "D", &[]); fn main() { S.run() }"#,
        r#"static S: Suite = suite("d", "D", &[#[cfg(any())] category("c", "C", &[])]); fn main() { S.run() }"#,
        r#"static S: Suite = suite("d", "D", CATEGORIES); fn main() { S.run() }"#,
        r#"static S: Suite = suite("d", "D", &[]); fn main() { if true { S.run() } }"#,
        r#"static S: Suite = suite("d", "D", &[]); fn main() {}"#,
        r#"static S: Suite = suite("d", "D", &[]).defer_display(true); fn main() { S.run() }"#,
        r#"static S: Suite = suite("d", "D", &[]).with_setup({ prepare }); fn main() { S.run() }"#,
        r#"static S: Suite = suite("d", "D", &[]).with_teardown({ finish }); fn main() { S.run() }"#,
        r#"static S: Suite = suite("d", "D", &[]).with_teardown(finish, other); fn main() { S.run() }"#,
    ] {
        assert!(source_suite(source).is_err(), "{source}");
    }
}

#[test]
fn build_lists_are_parsed_exactly() {
    let toml = "[[bin]]\nname = \"suite-smoke\"\npath = \"src/suite_smoke.rs\"\n\n[[bin]]\nname = \"x\" # c\npath = \"src/x.rs\"\n[dependencies]\nname = \"y\"\n";
    assert_eq!(cargo_bins(toml), [
        ("suite-smoke".to_string(), "src/suite_smoke.rs".to_string()),
        ("x".to_string(), "src/x.rs".to_string()),
    ]);
    let build = "A=(\n\"suite-nope\"\n)\nSTD_BINARIES=(\n    # \"suite-commented\"\n    \"a:b\"\n    \"suite-smoke\"\n)\n\"suite-after\"\n";
    assert_eq!(std_binaries(build), ["a:b", "suite-smoke"]);
}

/// Clock reads and bounded concurrency helpers make host scheduling observable.
/// Walk Rust tokens so comments and string literals cannot classify a suite.
fn uses_time_or_concurrency(tokens: proc_macro2::TokenStream) -> bool {
    tokens.into_iter().any(|token| match token {
        proc_macro2::TokenTree::Group(group) => uses_time_or_concurrency(group.stream()),
        proc_macro2::TokenTree::Ident(ident) => matches!(ident.to_string().as_str(),
            "CLOCK_GETTIME" | "clock_gettime" | "now_monotonic" | "sleep_ms"
            | "nanosleep" | "clock_nanosleep" | "pthread_create" | "spawn"
            | "poll" | "select" | "ppoll" | "alarm" | "setitimer"
            | "sched_yield" | "fork" | "POLL" | "SELECT" | "PPOLL"
            | "ALARM" | "SETITIMER" | "CLOCK_NANOSLEEP" | "SCHED_YIELD" | "FORK"),
        _ => false,
    })
}

#[test]
fn suites_using_time_or_concurrency_require_timing_metadata() {
    let root = repo_root();
    let mut checked = 0;
    for entry in fs::read_dir(root.join("docs/suites")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|ext| ext != "json") { continue; }
        let manifest: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        if is_skeleton_value(&manifest) { continue; }
        if manifest.get("hostRunner") == Some(&Value::Bool(true)) {
            checked += 1;
            assert_eq!(manifest.get("timingSensitive"), Some(&Value::Bool(true)),
                "{}: host runner timeouts and concurrency require timingSensitive=true", path.display());
            continue;
        }
        let id = manifest["id"].as_str().unwrap();
        let source = suite_text(&root, id).unwrap();
        let tokens = source.parse::<proc_macro2::TokenStream>().unwrap();
        if uses_time_or_concurrency(tokens) {
            checked += 1;
            assert_eq!(manifest.get("timingSensitive"), Some(&Value::Bool(true)),
                "{id}: cases use clocks or concurrency; set timingSensitive=true to classify this workload");
        }
    }
    assert!(checked > 0, "no timing-sensitive suite was checked");
}

#[test]
fn timing_classification_ignores_comments_and_literals() {
    assert!(!uses_time_or_concurrency(
        "// now_monotonic\nfn case() { let text = \"pthread_create\"; }".parse().unwrap()
    ));
    for name in ["poll", "select", "ppoll", "alarm", "setitimer",
                 "clock_nanosleep", "sched_yield", "fork"] {
        assert!(uses_time_or_concurrency(format!("fn case() {{ {name}(); }}").parse().unwrap()));
        assert!(uses_time_or_concurrency(format!("fn case() {{ sc(nr::{}, &[]); }}", name.to_uppercase()).parse().unwrap()));
    }
    for source in ["fn case() { time::now_monotonic(); }",
                   "fn case() { sc(nr::CLOCK_GETTIME, &[]); }",
                   "fn case() { std::thread::spawn(|| {}); }"] {
        assert!(uses_time_or_concurrency(source.parse().unwrap()));
    }
}

/// The GUI suites (docs/gui/plan.md section 2.2): every case passes or fails, so a suite
/// source may not call `skip`, whatever it imports or says in comments.
const GUI_SUITES: &[&str] = &["breengel", "window-manager", "ui-testing", "gui-apps"];

fn calls_skip(tokens: proc_macro2::TokenStream) -> bool {
    let tokens: Vec<proc_macro2::TokenTree> = tokens.into_iter().collect();
    tokens.iter().enumerate().any(|(i, token)| match token {
        proc_macro2::TokenTree::Group(group) => calls_skip(group.stream()),
        proc_macro2::TokenTree::Ident(ident) => ident == "skip" && matches!(tokens.get(i + 1),
            Some(proc_macro2::TokenTree::Group(group)) if group.delimiter() == proc_macro2::Delimiter::Parenthesis),
        _ => false,
    })
}

#[test]
fn gui_suites_never_skip() {
    let root = repo_root();
    let mut checked = 0;
    for id in GUI_SUITES {
        let Some(source) = suite_text(&root, id) else { continue };
        checked += 1;
        assert!(!calls_skip(source.parse().unwrap()), "{id}: a GUI suite's cases pass or fail; remove the call to skip");
    }
    assert!(checked > 0, "no GUI suite source was found");
}

#[test]
fn skip_calls_are_found_exactly() {
    assert!(calls_skip("fn c() -> CaseResult { skip(\"no device\") }".parse().unwrap()));
    assert!(calls_skip("fn c() -> CaseResult { if x { return suite::skip(why); } Ok(()) }".parse().unwrap()));
    assert!(!calls_skip("use libbreenix::suite::{fail, skip}; // skip(\"x\")\nfn c() { let s = \"skip(1)\"; let skipped = 0; }".parse().unwrap()));
}

/// The target ids an effort in `docs/efforts/path.json` may list, in the order a list gives them: the ids
/// `scripts/effort-target-guard.py` uses (docs/efforts/README.md, "Targets"). `x86-metal` marks an effort that
/// x86-64 leads on bare metal; alone it belongs in `metal.json`.
const TARGETS: [&str; 5] = ["arm64-qemu", "parallels", "vmware", "x86", "x86-metal"];

/// Problems with the efforts' optional `targets` and `targetsNote`: a list must be non-empty, known ids in
/// `TARGETS` order without repeats; a note is one line of text and only sits beside a list.
/// Vigil BreenixPath.swift:168,232-234 treats profiles without x86 as outOfScope.
fn effort_target_errors(path: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    for effort in path["efforts"].as_array().into_iter().flatten() {
        let id = effort["id"].as_str().unwrap_or("?");
        if effort.get("needsGpu").is_some_and(|value| value != &Value::Bool(true)) {
            errors.push(format!("{id}: \"needsGpu\" must be true or omitted"));
        }
        let note = effort.get("targetsNote");
        let Some(targets) = effort.get("targets") else {
            if note.is_some() {
                errors.push(format!("{id}: \"targetsNote\" without \"targets\""));
            }
            continue;
        };
        let names: Vec<&str> = match targets.as_array() {
            Some(list) if !list.is_empty() => list.iter().map(|t| t.as_str().unwrap_or("")).collect(),
            _ => {
                errors.push(format!("{id}: \"targets\" must be a non-empty list"));
                continue;
            }
        };
        let positions: Vec<Option<usize>> = names.iter().map(|n| TARGETS.iter().position(|t| t == n)).collect();
        for (name, position) in names.iter().zip(&positions) {
            if position.is_none() {
                errors.push(format!("{id}: unknown target {name:?} (expected one of {TARGETS:?})"));
            }
        }
        let known: Vec<usize> = positions.into_iter().flatten().collect();
        if known.windows(2).any(|pair| pair[0] >= pair[1]) {
            errors.push(format!("{id}: targets {names:?} repeat or are out of the order {TARGETS:?}"));
        } else if names == ["x86-metal"] {
            errors.push(format!("{id}: an effort measured on x86-metal alone belongs in docs/efforts/metal.json"));
        }
        match note {
            None => {}
            Some(Value::String(text)) if !text.trim().is_empty() && !text.contains('\n') => {}
            Some(_) => errors.push(format!("{id}: \"targetsNote\" must be non-empty text on one line")),
        }
    }
    errors
}

#[test]
fn effort_targets_are_known_and_ordered() {
    let root = repo_root();
    let guard = fs::read_to_string(root.join("scripts/effort-target-guard.py")).unwrap();
    let line = guard.lines().find(|line| line.starts_with("TARGETS = (")).expect("TARGETS in the guard");
    let mut guarded: Vec<&str> = line.split('\'').skip(1).step_by(2).collect();
    guarded.sort_unstable();
    let mut ours = TARGETS.to_vec();
    ours.sort_unstable();
    assert_eq!(guarded, ours, "the guard's TARGETS and this test's differ");

    let path: Value =
        serde_json::from_str(&fs::read_to_string(root.join("docs/efforts/path.json")).unwrap()).unwrap();
    let errors = effort_target_errors(&path);
    assert!(errors.is_empty(), "docs/efforts/path.json targets:\n{}", errors.join("\n"));
    let listed = path["efforts"].as_array().unwrap().iter().filter(|e| e.get("targets").is_some()).count();
    assert!(listed > 0, "no effort lists targets, so the check above read nothing");
}

#[test]
fn effort_target_lists_are_checked() {
    let check = |effort: Value| effort_target_errors(&serde_json::json!({ "efforts": [effort] }));
    assert!(check(serde_json::json!({"needsGpu": true})).is_empty());
    for value in [serde_json::json!(false), serde_json::json!("true"), Value::Null, serde_json::json!(1)] {
        assert_eq!(check(serde_json::json!({"needsGpu": value})).len(), 1);
    }
    let profiles = serde_json::json!([{ "id": "hw", "measure": { "profiles": "first-userspace" } }]);
    assert!(check(serde_json::json!({ "id": "a" })).is_empty());
    assert!(check(serde_json::json!({ "id": "a", "targets": ["arm64-qemu", "vmware"], "targetsNote": "later" }))
        .is_empty());
    assert!(check(serde_json::json!({ "id": "a", "targets": ["arm64-qemu", "parallels", "vmware"], "milestones": profiles })).is_empty());
    assert!(check(serde_json::json!({ "id": "a", "targets": ["arm64-qemu", "parallels", "vmware", "x86-metal"] })).is_empty());
    for bad in [
        serde_json::json!({ "id": "a", "targetsNote": "no list" }),
        serde_json::json!({ "id": "a", "targets": [] }),
        serde_json::json!({ "id": "a", "targets": "vmware" }),
        serde_json::json!({ "id": "a", "targets": ["qemu"] }),
        serde_json::json!({ "id": "a", "targets": ["x86-64"] }),
        serde_json::json!({ "id": "a", "targets": ["x86-metal"] }),
        serde_json::json!({ "id": "a", "targets": ["vmware", "parallels"] }),
        serde_json::json!({ "id": "a", "targets": ["x86-metal", "arm64-qemu"] }),
        serde_json::json!({ "id": "a", "targets": ["vmware", "vmware"] }),
        serde_json::json!({ "id": "a", "targets": ["vmware"], "targetsNote": "" }),
        serde_json::json!({ "id": "a", "targets": ["vmware"], "targetsNote": "two\nlines" }),
    ] {
        assert_eq!(check(bad.clone()).len(), 1, "{bad}");
    }
}

fn read_definition(root: &Path, file: &str) -> Value {
    serde_json::from_str(&fs::read_to_string(root.join(file)).unwrap()).unwrap()
}

/// Validate the independent stream without changing the main path's planned suite semantics.
fn metal_definition_errors(root: &Path, main: &Value, metal: &Value, boot: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    let mut ids = HashSet::new();
    for path in [main, metal] {
        for effort in path["efforts"].as_array().unwrap() {
            let id = effort["id"].as_str().unwrap_or("");
            if !is_id(id) || !ids.insert(id) {
                errors.push(format!("duplicate or invalid effort id {id:?}"));
            }
        }
    }
    for (key, expected) in [("catalog", "xtask/src/boot_stages.rs"), ("gateArch", "x86_64"),
                            ("bootProfile", "production"), ("scoring", "modes")] {
        if boot[key].as_str() != Some(expected) {
            errors.push(format!("metal boot path {key} must be {expected}"));
        }
    }
    let modes = boot["modes"].as_object().unwrap();
    let mut mode_names: Vec<&str> = modes.keys().map(String::as_str).collect();
    mode_names.sort_unstable();
    if mode_names != ["console", "default", "persistent", "persistent-install", "probe", "shell", "suite"] {
        errors.push("metal modes must be console, default, persistent, persistent-install, probe, shell and suite".into());
    }
    let catalog = read_definition(root,
        "tools/breenix-runs/Sources/BreenixRuns/Resources/boot-stages-x86_64.json");
    let catalog_names: HashSet<&str> = catalog["stages"].as_array().unwrap().iter()
        .map(|s| s["name"].as_str().unwrap()).collect();
    let host_events = ["console-ready", "power-on", "firmware-text", "post", "image-complete", "handoff"];
    let mut milestones = HashSet::new();
    let mut stage_names = HashSet::new();
    for milestone in boot["milestones"].as_array().unwrap() {
        let id = milestone["id"].as_str().unwrap_or("");
        if !is_id(id) || !milestones.insert(id) {
            errors.push(format!("duplicate or invalid metal boot milestone {id:?}"));
        }
        if milestone.get("stub").is_some_and(|stub| stub != true) {
            errors.push(format!("{id}: stub must be true or absent when finalized"));
        }
        let shapes = milestone["bootShapes"].as_array();
        if !shapes.is_some_and(|shapes| !shapes.is_empty()
            && shapes.iter().all(|shape| matches!(shape.as_str(), Some("ramdisk" | "install" | "disk-root" | "persistent")))
            && shapes.iter().collect::<HashSet<_>>().len() == shapes.len()) {
            errors.push(format!("{id}: bootShapes must name unique supported boot shapes"));
        }
        if let Some(boot_modes) = milestone.get("bootModes") {
            if !boot_modes.as_array().is_some_and(|names| !names.is_empty()
                && names.iter().all(|name| name.as_str().is_some_and(|name| modes.contains_key(name)))
                && names.iter().collect::<HashSet<_>>().len() == names.len()) {
                errors.push(format!("{id}: bootModes must name unique supported boot modes"));
            }
        }
        let lists = milestone["stages"].as_object().unwrap();
        if lists.is_empty() {
            errors.push(format!("{id}: stages must not be empty, including stubs"));
        }
        if milestone["kernel"] == true && !lists.contains_key("x86_64") {
            errors.push(format!("{id}: kernel milestone needs x86_64 stages"));
        }
        for (mode, stages) in lists {
            if mode != "x86_64" && !modes.contains_key(mode) {
                errors.push(format!("{id}: unknown metal stage mode {mode}"));
            }
            if mode == "x86_64" && milestone["kernel"] != true {
                errors.push(format!("{id}: x86_64 stages need kernel=true"));
            }
            let Some(stages) = stages.as_array().filter(|s| !s.is_empty()) else {
                errors.push(format!("{id}: stage list {mode} must not be empty"));
                continue;
            };
            for stage in stages {
                if let Some(name) = stage.as_str() {
                    stage_names.insert(name);
                    if !catalog_names.contains(name) {
                        errors.push(format!("{id}: unknown x86 catalog stage {name}"));
                    }
                    continue;
                }
                let name = stage["name"].as_str().unwrap_or("");
                if name.is_empty() {
                    errors.push(format!("{id}: inline stage needs a name"));
                }
                stage_names.insert(name);
                match (stage["marker"].as_str(), stage["host"].as_str()) {
                    (Some(marker), None) if !marker.is_empty() => {
                        if marker.split('|').any(|part| part.is_empty() || part.len() > 128) {
                            errors.push(format!("{id}: invalid serial marker"));
                        }
                        if stage.get("match").is_some() && stage["match"] != "line" && stage["match"] != "prefix" {
                            errors.push(format!("{id}: unknown marker match rule"));
                        }
                    }
                    (None, Some(host)) if host_events.contains(&host) => {}
                    _ => errors.push(format!("{id}: stage needs one serial marker or known host event")),
                }
            }
        }
    }
    for effort in metal["efforts"].as_array().unwrap() {
        let id = effort["id"].as_str().unwrap_or("");
        if !id.starts_with("metal-") || effort["targets"] != serde_json::json!(["x86-metal"]) {
            errors.push(format!("{id}: metal effort requires metal- id and exactly x86-metal"));
        }
        let mut own_ids = HashSet::new();
        for milestone in effort["milestones"].as_array().unwrap() {
            let mid = milestone["id"].as_str().unwrap_or("");
            if !is_id(mid) || !own_ids.insert(mid) {
                errors.push(format!("{id}: duplicate or invalid milestone {mid}"));
            }
            let measure = milestone["measure"].as_object().unwrap();
            if let Some(boot_id) = measure.get("bootPath").and_then(Value::as_str) {
                if measure.len() != 1 || !milestones.contains(boot_id) {
                    errors.push(format!("{id}/{mid}: unknown or mixed bootPath measure"));
                }
            } else if let Some(suite) = measure.get("suite").and_then(Value::as_str) {
                let file = root.join(format!("docs/suites/{suite}.json"));
                if !is_id(suite) || !file.is_file() {
                    errors.push(format!("{id}/{mid}: unknown suite {suite}"));
                    continue;
                }
                let manifest: Value = serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap();
                let known: HashSet<&str> = manifest["categories"].as_array().unwrap().iter()
                    .map(|c| c["id"].as_str().unwrap()).collect();
                let categories = measure.get("categories").and_then(Value::as_array);
                let mut seen = HashSet::new();
                if measure.len() != 2 || categories.is_none_or(|c| c.is_empty()) {
                    errors.push(format!("{id}/{mid}: suite needs categories"));
                }
                for category in categories.into_iter().flatten() {
                    let category = category.as_str().unwrap_or("");
                    if !known.contains(category) || !seen.insert(category) {
                        errors.push(format!("{id}/{mid}: unknown or repeated suite category {category}"));
                    }
                }
            } else {
                errors.push(format!("{id}/{mid}: unsupported metal measure"));
            }
        }
    }
    let mut first_ids = HashSet::new();
    for first in boot["firsts"].as_array().unwrap() {
        let id = first["id"].as_str().unwrap_or("");
        if !is_id(id) || !first_ids.insert(id) ||
            !stage_names.contains(first["stage"].as_str().unwrap_or("")) {
            errors.push(format!("{id}: invalid first or unknown stage"));
        }
        if let Some(suite) = first.get("suite").and_then(Value::as_str) {
            if !is_id(suite) || !root.join(format!("docs/suites/{suite}.json")).is_file() {
                errors.push(format!("{id}: unknown first suite"));
            }
        }
    }
    errors
}

#[test]
fn metal_stream_is_independent_and_resolves_its_measures() {
    let root = repo_root();
    let main = read_definition(&root, "docs/efforts/path.json");
    let metal = read_definition(&root, "docs/efforts/metal.json");
    let boot = read_definition(&root, "docs/metal/boot-path.json");
    let errors = metal_definition_errors(&root, &main, &metal, &boot);
    assert!(errors.is_empty(), "metal definitions:\n{}", errors.join("\n"));
    assert_eq!(metal["efforts"].as_array().unwrap().iter().map(|e| e["id"].as_str().unwrap())
        .collect::<Vec<_>>(), ["metal-bring-up", "metal-userspace", "metal-network", "metal-storage", "metal-console", "metal-gt710"]);
    assert_eq!(boot["milestones"][0]["id"], "delivery");
    assert_eq!(boot["milestones"][1]["id"], "first-light");
    assert!(boot["milestones"][0].get("stub").is_none());
    assert!(boot["milestones"][1].get("stub").is_none());
    let milestone = |id: &str| boot["milestones"].as_array().unwrap().iter()
        .find(|m| m["id"] == id).unwrap();
    assert_eq!(milestone("smp")["stages"]["x86_64"][1]["marker"], "[smp] online=4 reported=4");
    assert_eq!(boot["firsts"][2]["stage"], "Four CPUs online and reported");
    assert_eq!(milestone("ramdisk-root")["stages"]["x86_64"].as_array().unwrap().len(), 3);
    for id in ["sata-ahci", "disk-io", "disk-filesystem"] {
        assert!(metal["efforts"][3]["milestones"].as_array().unwrap().iter()
            .any(|m| m["measure"]["bootPath"] == id));
        assert!(!milestone(id)["stages"]["probe"].as_array().unwrap().is_empty());
    }
    let suite_markers: HashSet<&str> = milestone("suite-finished")["stages"]["suite"][0]["marker"]
        .as_str().unwrap().split('|').collect();
    let expected_markers: HashSet<String> = fs::read_dir(root.join("docs/suites")).unwrap()
        .map(Result::unwrap).map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .map(|path| {
            let manifest: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            format!("SUITE {} DONE", manifest["id"].as_str().unwrap())
        }).collect();
    assert_eq!(suite_markers, expected_markers.iter().map(String::as_str).collect());
    assert_eq!(boot["firsts"][7]["suite"], "networking");
    assert!(!boot["firsts"].as_array().unwrap().iter().any(|first| first["id"] == "first-local-login"));
    for id in ["fb-console", "xhci", "usb-keyboard", "console-login"] {
        assert!(metal["efforts"][4]["milestones"].as_array().unwrap().iter()
            .any(|m| m["measure"]["bootPath"] == id));
        let shapes = if id == "console-login" {
            serde_json::json!(["ramdisk", "install", "disk-root"])
        } else {
            serde_json::json!(["ramdisk", "install", "disk-root", "persistent"])
        };
        assert_eq!(milestone(id)["bootShapes"], shapes);
    }
    assert_eq!(boot["milestones"][0]["stages"]["x86_64"].as_array().unwrap().iter()
        .filter_map(|s| s["host"].as_str()).collect::<Vec<_>>(),
        ["console-ready", "power-on", "firmware-text", "post", "image-complete"]);
    // Fatal entries are regular expressions to the two scorers that read this file
    // (scripts/metal/metal_score.py, Vigil's BreenixBootPath). The x86 panic handler prints
    // `KERNEL PANIC: <message>` and `panic location: ...` rather than Rust's `panicked at`,
    // so the metal stream also matches that banner (9d9eb34d).
    assert_eq!(boot["fatal"], serde_json::json!([
        "panicked at kernel/src/|KERNEL PANIC[:!]",
        "!!! SOFT LOCKUP DETECTED !!!",
        "^BREENIX_ROOT_MOUNT_FATAL errno=[0-9]+$",
    ]));
    let x86_panic = fs::read_to_string(root.join("kernel/src/main.rs")).unwrap();
    assert!(x86_panic.contains(r#"kernel::serial::panic_print(format_args!("\r\nKERNEL PANIC: {}\r\n", info.message()));"#),
        "the x86 panic banner changed; update the metal fatal pattern with it");
    assert!(x86_panic.contains(r#"BREENIX_ROOT_MOUNT_FATAL errno={}"#),
        "the root mount fatal record changed; update the metal fatal pattern with it");
}

#[test]
fn metal_definition_contract_rejects_invalid_inputs() {
    let root = repo_root();
    let main = read_definition(&root, "docs/efforts/path.json");
    let metal = read_definition(&root, "docs/efforts/metal.json");
    let boot = read_definition(&root, "docs/metal/boot-path.json");
    for (pointer, value) in [
        ("/efforts/0/id", main["efforts"][0]["id"].clone()),
        ("/efforts/0/targets", serde_json::json!(["x86-metal", "x86"])),
        ("/efforts/0/targets", Value::Null),
        ("/efforts/0/milestones/0/measure/bootPath", serde_json::json!("missing")),
        ("/efforts/1/milestones/3/measure/suite", serde_json::json!("missing")),
        ("/efforts/1/milestones/3/measure/categories", serde_json::json!(["missing"])),
    ] {
        let mut bad = metal.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        assert!(!metal_definition_errors(&root, &main, &bad, &boot).is_empty(), "{pointer}");
    }
    for value in [
        serde_json::json!([]),
        serde_json::json!(["sutie"]),
        serde_json::json!(["shell", "shell"]),
        serde_json::json!("shell"),
        serde_json::json!([null]),
    ] {
        let mut bad = boot.clone();
        bad["milestones"][0]["bootModes"] = value;
        assert!(metal_definition_errors(&root, &main, &metal, &bad)
            .iter().any(|error| error.contains("bootModes")));
    }
    let mut finalized = boot.clone();
    for milestone in finalized["milestones"].as_array_mut().unwrap() {
        milestone.as_object_mut().unwrap().remove("stub");
    }
    assert!(metal_definition_errors(&root, &main, &metal, &finalized).is_empty());
    for (pointer, value) in [
        ("/milestones/0/bootShapes", serde_json::json!(["unknown"])),
        ("/milestones/0", {
            let mut invalid = boot["milestones"][0].clone();
            invalid["stub"] = serde_json::json!("true");
            invalid
        }),
        ("/scoring", serde_json::json!("arch")),
        ("/gateArch", serde_json::json!("aarch64")),
        ("/milestones/0/stages/x86_64/0/host", serde_json::json!("missing")),
        ("/milestones/1/stages/x86_64/0", serde_json::json!("ARM64 kernel starting")),
        ("/milestones/1/stages", serde_json::json!({"desktop": ["Kernel entry point"]})),
        ("/milestones/2/stages", serde_json::json!({})),
        ("/firsts/0/stage", serde_json::json!("missing")),
    ] {
        let mut bad = boot.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        assert!(!metal_definition_errors(&root, &main, &metal, &bad).is_empty(), "{pointer}");
    }
}

#[test]
fn setup_is_silent_and_cannot_bypass_the_table() {
    let table = r#"static S: Suite = suite("d", "D", &[]);"#;
    assert!(source_suite(&format!("{table} fn prepare() -> Result<(), ()> {{ Ok(()) }} fn main() {{ let _ = prepare(); S.run() }}")).is_ok());
    for setup in ["return;", r#"println!("early");"#, "std::process::exit(0);", "let _ = prepare()?;", "prepare();"] {
        assert!(source_suite(&format!(r#"{table} fn prepare() {{ eprintln!("hidden"); }} fn main() {{ {setup} S.run() }}"#)).is_err(), "{setup}");
    }
}

#[test]
fn reported_setup_and_case_observation_preserve_the_table() {
    let table = r#"static S: Suite = suite("d", "D", &[]).with_case_observer(observe);"#;
    let prepare = r#"fn prepare() -> Result<(), String> { Err("input missing".into()) }"#;
    let source = |body: &str| format!("{table} {prepare} fn main() {{ {body} }}");
    let (suite, categories) = source_suite(&source("S.setup(prepare); S.run()")).unwrap();
    assert_eq!(suite.id, "d");
    assert!(categories.is_empty());
    for body in [
        "OTHER.setup(prepare); S.run()",
        "S.setup(prepare); return; S.run()",
        "S.setup(|| { std::process::exit(0); }); S.run()",
        "S.setup(|| { panic!(); }); S.run()",
    ] {
        assert!(source_suite(&source(body)).is_err(), "{body}");
    }
}

#[test]
fn collection_metadata_is_optional_and_strict() {
    let mut manifest = serde_json::json!({"id":"demo", "title":"Demo", "area":"gui",
        "summary":"Collection fixture", "binary":"/sbin/suite-demo",
        "categories":[{"id":"c","title":"C","cases":[{"id":"a","title":"A"}]}]});
    let dir = std::env::temp_dir().join(format!("suite-collects-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("demo.json");
    let validate = |value: &Value| {
        fs::write(&path, value.to_string()).unwrap();
        let mut errors = Vec::new();
        read_manifest(&path, &mut errors);
        errors
    };
    assert!(validate(&manifest).is_empty());
    manifest["categories"][0]["cases"][0]["collects"] = serde_json::json!(true);
    assert!(validate(&manifest).is_empty());
    for invalid in [serde_json::json!(false), serde_json::json!(null),
        serde_json::json!("true"), serde_json::json!(1)] {
        manifest["categories"][0]["cases"][0]["collects"] = invalid;
        assert!(validate(&manifest).iter().any(|error| error.contains("collects")));
    }
    manifest["categories"][0]["cases"][0].as_object_mut().unwrap().remove("collects");
    manifest["categories"][0]["cases"][0]["unknown"] = serde_json::json!(true);
    assert!(validate(&manifest).iter().any(|error| error.contains("unexpected key \"unknown\"")));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn aggregate_is_optional_and_strict_and_unknown_keys_stay_rejected() {
    let root = repo_root();
    let manifest: Value = serde_json::from_str(&fs::read_to_string(root.join("docs/suites/ui-testing.json")).unwrap()).unwrap();
    let dir = std::env::temp_dir().join(format!("suite-aggregate-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("ui-testing.json");
    let validate = |value: &Value| {
        fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
        let mut errors = Vec::new();
        assert!(read_manifest(&path, &mut errors).is_some());
        errors
    };
    let mut value = manifest.clone();
    value.as_object_mut().unwrap().remove("aggregate");
    assert!(validate(&value).is_empty());
    for valid in ["after E22 22.8", "after E0 0.0", "after E123 456.789"] {
        value["aggregate"] = serde_json::json!(valid);
        assert!(validate(&value).is_empty(), "{valid}");
    }
    for invalid in [serde_json::json!(null), serde_json::json!(true), serde_json::json!(22),
        serde_json::json!("after E22 22"), serde_json::json!("after E 22.8"),
        serde_json::json!("after E22 22x8"), serde_json::json!("after E22 22.8\n"),
        serde_json::json!(" after E22 22.8"), serde_json::json!("after E22 22.8 extra")] {
        value["aggregate"] = invalid.clone();
        assert!(validate(&value).iter().any(|error| error.contains("aggregate")), "{invalid}");
    }
    value = manifest;
    value["unknown"] = serde_json::json!(true);
    assert!(validate(&value).iter().any(|error| error.contains("unexpected key \"unknown\"")));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn evidence_upload_runs_the_table_and_cannot_bypass_it() {
    let table = r#"static SUITE: Suite = suite("ui-testing", "UI testing", &[]);"#;
    assert!(source_suite(&format!("{table} fn main() {{ SUITE.with_evidence_upload().run() }}")).is_ok());
    for body in [
        "return; SUITE.with_evidence_upload().run()",
        "std::process::exit(0); SUITE.with_evidence_upload().run()",
        "if true { return; } SUITE.with_evidence_upload().run()",
        "SUITE.with_evidence_upload()",
        "SUITE.with_evidence_upload(1).run()",
        "SUITE.other().run()",
        "SUITE.with_evidence_upload().other().run()",
    ] {
        assert!(source_suite(&format!("{table} fn main() {{ {body} }}")).is_err(), "{body}");
    }
}

#[test]
fn session_case_declarations_preserve_the_case_table() {
    let source = r#"static S: Suite = suite("demo", "Demo", &[category("c", "C", &[
        case("a", "A", a).session(libuitest::supervisor::serve),
        case("b", "B", b),
    ])]).gui(); fn main() { S.run() }"#;
    let (_, categories) = source_suite(source).unwrap();
    assert_eq!(categories[0].cases.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    let collecting = source.replace("session(libuitest::supervisor::serve)", "session(libuitest::supervisor::serve).collects()");
    assert_eq!(source_suite(&collecting).unwrap().1, categories);
    for bad in ["collects(1)", "collects::<u8>()", "collects().collects()", "unknown()"] {
        assert!(source_suite(&collecting.replace("collects()", bad)).is_err(), "{bad}");
    }
    for bad in ["session()", "session(a, b)", "session(|| hidden())", "session(other::serve)", "unknown(libuitest::supervisor::serve)"] {
        assert!(source_suite(&source.replace("session(libuitest::supervisor::serve)", bad)).is_err(), "{bad}");
    }
    // Declared frame checks sit between the session and collection, are literal and are kept.
    let serve = "session(libuitest::supervisor::serve)";
    let checked = source.replace(serve, &format!(r#"{serve}.checks(&["initial", "typed"])"#));
    let (_, read) = source_suite(&checked).unwrap();
    assert_eq!(read[0].cases[0].checks, ["initial", "typed"]);
    assert!(read[0].cases[1].checks.is_empty());
    let both = source.replace(serve, &format!(r#"{serve}.checks(&["initial"]).collects()"#));
    assert_eq!(source_suite(&both).unwrap().1[0].cases[0].checks, ["initial"]);
    for bad in [r#"checks(&[])"#, r#"checks(&["x", "x"])"#, r#"checks(&["Not An Id"])"#, "checks(&[NAME])",
        "checks(NAMES)", r#"checks(&["x"], &["y"])"#, r#"checks::<u8>(&["x"])"#,
        r#"checks(&["x"]).checks(&["y"])"#, r#"collects().checks(&["x"])"#] {
        assert!(source_suite(&source.replace(serve, &format!("{serve}.{bad}"))).is_err(), "{bad}");
    }
    assert!(source_suite(&source.replace(serve, &format!(r#"checks(&["x"]).{serve}"#))).is_err(), "checks before session");
    let root = repo_root();
    let (_, files) = suite_files(&root, "ui_testing").unwrap();
    let (_, categories) = source_suite_files(&files).unwrap();
    let count: usize = categories.iter().map(|c| c.cases.len()).sum();
    assert_eq!(count, 108);
}


#[test]
fn frame_checks_are_optional_and_strict() {
    let mut manifest = serde_json::json!({"id":"ui-testing", "title":"UI test framework",
        "area":"gui", "summary":"Schema fixture", "binary":"/sbin/suite-ui-testing",
        "categories":[{"id":"frames","title":"Frames","cases":[{"id":"mask","title":"Masks"}]}]});
    let rows: Value = serde_json::from_str(include_str!("fixtures/frame-schema-v1.json")).unwrap();
    let dir = std::env::temp_dir().join(format!("suite-frames-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("ui-testing.json");
    let validate = |value: &Value| {
        fs::write(&path, value.to_string()).unwrap();
        let mut errors = Vec::new();
        read_manifest(&path, &mut errors);
        errors
    };
    let baseline_errors = validate(&manifest);
    assert!(baseline_errors.is_empty(), "{baseline_errors:?}");
    manifest["frameChecks"] = serde_json::json!([rows[0]["check"]]);
    let checked = validate_frame_checks(&manifest["frameChecks"], None, frame_cases::FORMULAS).unwrap();
    assert_eq!(checked[0].definition, rows[0]["check"]);
    assert!(validate(&manifest).is_empty(), "a valid frameChecks entry must be admitted: {:?}", validate(&manifest));
    for invalid in [serde_json::json!({}), serde_json::json!([{"version":2}])] {
        manifest["frameChecks"] = invalid;
        assert!(!validate(&manifest).is_empty());
    }
    manifest["frameChecks"] = serde_json::json!([]);
    manifest["unknownFrameKey"] = serde_json::json!(true);
    assert!(validate(&manifest).iter().any(|e|e.contains("unknownFrameKey")));
    fs::remove_dir_all(dir).unwrap();
}


#[test]
fn frame_schema_guest_and_host_agree_over_fixtures() {
    for row in frame_cases::fixtures() {
        let mut values = Vec::new();
        if let Some(prev) = row.get("previous") {values.push(prev.clone());}
        values.push(row["check"].clone());
        let frame = Some((row["frame"][0].as_u64().unwrap() as u32, row["frame"][1].as_u64().unwrap() as u32));
        let host = validate_frame_checks(&Value::Array(values), frame, frame_cases::FORMULAS);
        let guest = frame_cases::verdict(&row);
        assert_eq!(host.is_ok(), guest.is_ok(), "host/guest disagreement: {}: {host:?} / {guest:?}",row["name"]);
        assert_eq!(host.as_ref().err(), guest.as_ref().err(), "refusal differs: {}", row["name"]);
        match (guest, row["error"].as_str()) {
            (Ok(check), None) => assert_eq!(check.compared_area,host.unwrap().last().unwrap().compared_area),
            (Err(error), Some(expected)) => assert!(error.contains(expected),"{}: expected {expected}, got {error}",row["name"]),
            (result, expected) => panic!("{}: expected {expected:?}, got {result:?}",row["name"]),
        }
    }
    frame_cases::unknown_field().unwrap();
    frame_cases::mask().unwrap();
    frame_cases::mask_cap().unwrap();
    frame_cases::formula_params().unwrap();
    frame_cases::schema_version().unwrap();
    frame_cases::structural_vacuous().unwrap();
}

#[test]
fn network_shares_manifest_declares_ufs_and_smb_cases() {
    let path = repo_root().join("docs/suites/network-shares.json");
    let value: Value = serde_json::from_str(&fs::read_to_string(&path).expect("network-shares manifest")).unwrap();
    let mut errors = Vec::new();
    let manifest = read_manifest(&path, &mut errors).expect("valid manifest");
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    assert_eq!(value["binary"], "/sbin/suite-network-shares");
    assert_eq!(value["aggregate"], "after E23 23.8");
    assert_eq!(manifest.categories.len(), 3);
    assert_eq!(manifest.categories[0].entry.id, "ufs");
    assert_eq!(manifest.categories[0].cases.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["mount-list", "create-write-read", "rename-replace", "directory-relative", "write-open-progress", "dirs-unlink", "statfs", "atomic-save", "daemon-death", "timeout-eio", "non-root-refused"]);
    assert_eq!(manifest.categories[1].entry.id, "smb");
    assert_eq!(manifest.categories[1].cases.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["shares-mount-list", "write-read", "rename-replace", "delete", "dirs", "atomic-save", "read-only-refused", "wrong-password", "server-restart", "umount-open-files"]);
    assert_eq!(manifest.categories[2].entry.id, "shares");
    assert_eq!(manifest.categories[2].cases.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["mount-all", "mount-list", "ls-cp"]);
    let (_, files) = suite_files(&repo_root(), "network_shares").expect("network-shares source");
    let (suite, categories) = source_suite_files(&files).expect("network-shares case table");
    assert_eq!(suite.id, manifest.id);
    assert_eq!(suite.title, manifest.title);
    assert_eq!(categories, manifest.categories);
}

#[test]
fn guskit_manifest_includes_smb_save_cases() {
    let value: Value = serde_json::from_str(&fs::read_to_string(repo_root().join("docs/suites/gui-apps.json")).unwrap()).unwrap();
    let category = value["categories"].as_array().unwrap().iter().find(|c| c["id"] == "guskit").unwrap();
    let cases = category["cases"].as_array().unwrap();
    for id in ["smb-save-open", "smb-save-fails-cleanly", "smb-share-gone"] {
        assert!(cases.iter().any(|c| c["id"] == id), "missing guskit/{id}");
    }
}

#[test]
fn guskit_step_selects_smb_save_cases() {
    let value: Value = serde_json::from_str(&fs::read_to_string(repo_root().join("docs/gui/gt710-step-23-5.json")).unwrap()).unwrap();
    let cases = value["cases"].as_array().unwrap();
    for id in ["guskit/smb-save-open", "guskit/smb-save-fails-cleanly", "guskit/smb-share-gone"] {
        assert!(cases.iter().any(|c| c == id), "missing {id}");
    }
}

#[test]
fn toolchain_manifest_registers_bootstrap_abi_tls_cases() {
    let path = repo_root().join("docs/suites/toolchain.json");
    let mut errors = Vec::new();
    let manifest = read_manifest(&path, &mut errors).expect("toolchain manifest");
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let (_, files) = suite_files(&repo_root(), "toolchain").expect("toolchain source");
    let (_, guest) = source_suite_files(&files).expect("toolchain guest table");
    for (id, expected) in [
        ("bootstrap", & ["c-calls-rust", "rust-calls-c"][..]),
        ("abi", & ["aggregates-exhaustion", "varargs", "sse-float", "x87-long-double"][..]),
        ("tls", & ["template-init-zero-fill-aligned", "errno-per-thread", "tls-across-fork-exec"][..]),
    ] {
        let category = manifest.categories.iter().find(|category| category.entry.id == id).unwrap();
        assert_eq!(category.cases.iter().map(|case| case.id.as_str()).collect::<Vec<_>>(), expected);
        assert_eq!(guest.iter().find(|category| category.entry.id == id), Some(category));
    }
}

#[test]
fn toolchain_manifest_registers_c11_cases() {
    let root = repo_root();
    let path = root.join("docs/suites/toolchain.json");
    let mut errors = Vec::new();
    let manifest = read_manifest(&path, &mut errors).expect("toolchain manifest");
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let (_, files) = suite_files(&root, "toolchain").expect("toolchain source");
    let (_, guest) = source_suite_files(&files).expect("toolchain guest table");
    let category = manifest
        .categories
        .iter()
        .find(|category| category.entry.id == "c11")
        .expect("C11 manifest category");
    assert_eq!(
        category.cases.iter().map(|case| case.id.as_str()).collect::<Vec<_>>(),
        [
            "declarations-initializers",
            "generic-static-assert-alignment",
            "floating",
            "atomics",
            "constraint-diagnostics",
            "profile-macros",
        ],
    );
    assert_eq!(
        guest.iter().find(|category| category.entry.id == "c11"),
        Some(category),
    );
}

#[test]
fn toolchain_manifest_registers_c17_libc_cases() {
    let root = repo_root();
    let mut errors = Vec::new();
    let manifest = read_manifest(&root.join("docs/suites/toolchain.json"), &mut errors).unwrap();
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let (_, files) = suite_files(&root, "toolchain").unwrap();
    let (_, guest) = source_suite_files(&files).unwrap();
    let categories = fs::read_to_string(root.join("userspace/libc-suite/categories")).unwrap();
    let libc: Vec<_> = categories.lines().filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .map(|line| line.split_whitespace().next().unwrap()).collect();
    for (id, expected) in [("c17", vec!["corrections", "o2-expect", "rounding-math"]), ("libc-suite", libc)] {
        let category = manifest.categories.iter().find(|category| category.entry.id == id).unwrap();
        assert_eq!(category.cases.iter().map(|case| case.id.as_str()).collect::<Vec<_>>(), expected);
        assert_eq!(guest.iter().find(|category| category.entry.id == id), Some(category));
    }
}

#[test]
fn arm_selection_unchanged() {
    let path: Value = serde_json::from_str(&fs::read_to_string(repo_root().join("docs/efforts/path.json")).unwrap()).unwrap();
    let effort = path["efforts"].as_array().unwrap().iter().find(|e| e["id"] == "toolchain").unwrap();
    let c11 = effort["milestones"].as_array().unwrap().iter().find(|m| m["id"] == "c11").unwrap();
    assert_eq!(c11["measure"]["categories"], serde_json::json!(["c11"]));
    let source = fs::read_to_string(repo_root().join("userspace/programs/src/fixture/toolchain-cc-cases-aarch64")).unwrap();
    assert_eq!(source.lines().count(), 30);
}

#[test]
fn toolchain_manifest_registers_busybox_chain() {
    let root = repo_root();
    let mut errors = Vec::new();
    let manifest = read_manifest(&root.join("docs/suites/toolchain.json"), &mut errors).unwrap();
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let (_, files) = suite_files(&root, "toolchain").unwrap();
    let (_, guest) = source_suite_files(&files).unwrap();
    for (id, expected) in [
        ("gnu-workloads", &["gnu-c-extensions", "gnu-make-features", "kbuild-host-programs"][..]),
        ("busybox", &[
            "unpack", "patch", "generators", "configure", "inventory",
            "build-libbb-1", "build-libbb-2", "build-libbb-3", "build-libbb-4",
            "build-applets-1", "build-applets-2", "build-applets-3", "build-applets-4",
            "link-and-list", "required-usage",
        ][..]),
    ] {
        let category = manifest.categories.iter().find(|category| category.entry.id == id).unwrap();
        assert_eq!(category.cases.iter().map(|case| case.id.as_str()).collect::<Vec<_>>(), expected);
        assert_eq!(guest.iter().find(|category| category.entry.id == id), Some(category));
    }
    let make = manifest.categories.iter().find(|category| category.entry.id == "make").unwrap();
    assert_eq!(
        make.cases.iter().map(|case| case.id.as_str()).collect::<Vec<_>>(),
        ["graph-order", "noop-when-current", "suffix-inference", "macro-precedence",
         "failure-status", "archive-members", "include-remake", "recursive-makeflags"],
    );
    assert_eq!(guest.iter().find(|category| category.entry.id == "make"), Some(make));
}

#[test]
fn toolchain_manifest_registers_kernel_asm_cases() {
    let root = repo_root();
    let mut errors = Vec::new();
    let manifest = read_manifest(&root.join("docs/suites/toolchain.json"), &mut errors).unwrap();
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let category = manifest.categories.iter().find(|category| category.entry.id == "kernel-asm").unwrap();
    assert_eq!(category.cases.iter().map(|case| case.id.as_str()).collect::<Vec<_>>(),
        ["four-objects-match-record", "breakpoint-roundtrip", "privileged-encodings"]);
}

#[test]
fn toolchain_runner_registers_kernel_asm_cases() {
    let root = repo_root();
    let (_, files) = suite_files(&root, "toolchain").unwrap();
    let (_, categories) = source_suite_files(&files).unwrap();
    let category = categories.iter().find(|category| category.entry.id == "kernel-asm").unwrap();
    assert_eq!(category.cases.iter().map(|case| case.id.as_str()).collect::<Vec<_>>(),
        ["four-objects-match-record", "breakpoint-roundtrip", "privileged-encodings"]);
}

#[test]
fn toolchain_registry_matches_accepted_cases_per_target() {
    let root = repo_root();
    let (_, files) = suite_files(&root, "toolchain").unwrap();
    let (_, guest) = source_suite_files(&files).unwrap();
    let mut errors = Vec::new();
    let manifest = read_manifest(&root.join("docs/suites/toolchain.json"), &mut errors).unwrap();
    assert!(errors.is_empty(), "{}", errors.join("\n"));

    // Case order from the accepted ARM64 head 5b5f8a35, followed by A6.
    let expected: Vec<_> = [
        "inputs sysroot-manifest reference-corpus-runs",
        "assembler encodings-match object-runs bad-input-located",
        "linker links-reference-objects got-and-archives tls-template archive-tools undefined-located duplicate-located",
        "c-core hello hello-over-ssh corpus-three-producers stages-agree diagnostic-located",
        "make graph-order noop-when-current suffix-inference macro-precedence failure-status archive-members include-remake recursive-makeflags",
        "project builds-and-runs noop-rebuild header-rebuild",
        "bootstrap c-calls-rust rust-calls-c",
        "abi aggregates-exhaustion varargs sse-float x87-long-double",
        "tls template-init-zero-fill-aligned errno-per-thread tls-across-fork-exec",
        "c11 declarations-initializers generic-static-assert-alignment floating atomics constraint-diagnostics profile-macros",
        "c17 corrections o2-expect rounding-math",
        "libc-suite dirent-glob getopt-env locale-wchar math pthread stdio string-stdlib",
        "busybox unpack patch generators configure inventory build-libbb-1 build-libbb-2 build-libbb-3 build-libbb-4 build-applets-1 build-applets-2 build-applets-3 build-applets-4 link-and-list required-usage",
        "gnu-workloads gnu-c-extensions gnu-make-features kbuild-host-programs",
        "kernel-asm four-objects-match-record breakpoint-roundtrip privileged-encodings",
    ].iter().flat_map(|row| {
        let (category, cases) = row.split_once(' ').unwrap();
        cases.split_whitespace().map(move |case| format!("{category}/{case}"))
    }).collect();
    for arch in ["aarch64", "x86_64"] {
        for (name, categories) in [("guest", &guest), ("manifest", &manifest.categories)] {
            let cases: Vec<_> = categories.iter().flat_map(|category| {
                category.cases.iter()
                    .filter(|case| case.targets.is_empty() || case.targets.iter().any(|target| target == arch))
                    .map(|case| format!("{}/{}", category.entry.id, case.id))
            }).collect();
            assert_eq!(cases, expected, "{name} case registry for {arch}");
        }
    }
}

#[test]
fn rust_host_manifest_matches_table() {
    let root = repo_root();
    let mut errors = Vec::new();
    let manifest = read_manifest(&root.join("docs/suites/rust-host.json"), &mut errors).expect("rust-host manifest");
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let (_, files) = suite_files(&root, "rust_host").expect("rust-host source");
    let (suite, guest) = source_suite_files(&files).expect("rust-host guest table");
    assert_eq!(suite.id, manifest.id);
    assert_eq!(manifest.categories.len(), 2);
    assert_eq!(manifest.categories[0].entry.id, "libc-surface");
    assert_eq!(
        manifest.categories[0].cases.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["startup-order", "memory-limits", "file-mmap", "process-pipes-locks"],
    );
    assert_eq!(manifest.categories[1].entry.id, "unwind");
    assert_eq!(manifest.categories[1].cases.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["catch-unwind-nested", "unwind-through-c-frame", "float-ffi-psabi"]);
    assert_eq!(guest, manifest.categories);
}

#[test]
fn cxx_runtime_manifest_matches_table() {
    let root = repo_root();
    let mut errors = Vec::new();
    let manifest = read_manifest(&root.join("docs/suites/cxx-runtime.json"), &mut errors).expect("cxx-runtime manifest");
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let (_, files) = suite_files(&root, "cxx_runtime").expect("cxx-runtime source");
    let (suite, guest) = source_suite_files(&files).expect("cxx-runtime guest table");
    assert_eq!(suite.id, manifest.id);
    assert_eq!(manifest.categories.len(), 1);
    assert_eq!(manifest.categories[0].entry.id, "cxx-runtime");
    assert_eq!(manifest.categories[0].cases.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["static-init-order", "guarded-static-8-threads", "containers-and-threads"]);
    assert_eq!(guest, manifest.categories);
}

#[test]
fn llvm_manifest_matches_table() {
    let root = repo_root();
    let mut errors = Vec::new();
    let manifest = read_manifest(&root.join("docs/suites/llvm.json"), &mut errors).expect("llvm manifest");
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let (_, files) = suite_files(&root, "llvm").expect("llvm source");
    let (suite, guest) = source_suite_files(&files).expect("llvm guest table");
    assert_eq!(suite.id, manifest.id);
    assert_eq!(manifest.categories.len(), 1);
    assert_eq!(manifest.categories[0].entry.id, "llvm");
    // One case per corpus object (each one llc run, ruling 68's regroup of a
    // composite case over 30 s), in expect.json order, then the linked program.
    let expect: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(root.join("toolchain/rust-host/k4/corpus/expect.json")).unwrap(),
    ).unwrap();
    let mut expected: Vec<String> = expect["objects"].as_array().unwrap().iter()
        .map(|object| format!("llc-{}-equals-mac",
            object["input"].as_str().unwrap().strip_suffix(".ll").unwrap()))
        .collect();
    assert_eq!(expected.len(), 5);
    expected.push("llc-object-runs".into());
    assert_eq!(manifest.categories[0].cases.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        expected.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(guest, manifest.categories);
}

#[test]
fn aarch64_dynamic_manifest_matches_guest_table() {
    let root = repo_root();
    let mut errors = Vec::new();
    let manifest = read_manifest(&root.join("docs/suites/dynamic.json"), &mut errors)
        .expect("dynamic manifest");
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let (_, files) = suite_files(&root, "dynamic").expect("dynamic suite source");
    let (suite, guest) = source_suite_files(&files).expect("dynamic guest table");
    assert_eq!(suite.id, manifest.id);
    assert_eq!(suite.title, manifest.title);
    assert_eq!(guest, manifest.categories);
    assert_eq!(manifest.categories.len(), 1);
    let cases = &manifest.categories[0].cases;
    assert_eq!(
        cases.iter().map(|case| case.id.as_str()).collect::<Vec<_>>(),
        ["interp-runs-program", "missing-interp-fails", "dso-relocs-and-tls", "panic-across-dso"],
    );
    assert!(cases.iter().all(|case| {
        case.targets.is_empty() || case.targets.iter().any(|target| target == "aarch64")
    }));
    for (_, source) in files {
        let file = syn::parse_file(&source).expect("dynamic suite parses");
        assert!(
            file.attrs.iter().all(|attribute| !attribute.path().is_ident("cfg")),
            "the shared guest runner must be compiled on AArch64",
        );
    }
}

#[test]
fn rustc_manifest_matches_table() {
    let root = repo_root();
    let mut errors = Vec::new();
    let manifest = read_manifest(&root.join("docs/suites/rustc.json"), &mut errors).expect("rustc manifest");
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    assert_eq!(manifest.id, "rustc");
    assert_eq!(manifest.categories.len(), 1);
    assert_eq!(manifest.categories[0].entry.id, "rustc");
    assert_eq!(manifest.categories[0].cases.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["identity-and-sysroot", "hello-object-equals-mac", "diagnostic-located"]);
    let (_, files) = suite_files(&root, "rustc").expect("rustc source");
    let source = fs::read_to_string(root.join("userspace/programs/src/suite_rustc.rs")).unwrap();
    assert!(source.contains(".case_limit_ms(60_000)"), "rustc cases need provisional 60 s allowances");
    let (suite, guest) = source_suite_files(&files).expect("rustc guest table");
    assert_eq!(suite.id, manifest.id);
    assert_eq!(suite.title, manifest.title);
    assert_eq!(guest, manifest.categories);
}
