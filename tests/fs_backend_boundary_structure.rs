use std::fs;
use std::path::{Path, PathBuf};

/// The staged migration in docs/fs/breenfs-design.md section 1.1 lowers this
/// ext2-only ceiling at each stage and never raises it.
/// claim-lint:ok: Staged migration requirement in docs/fs/breenfs-design.md section 1.1.
const CEILING: usize = 0;

#[test]
fn attribute_syscalls_use_the_trait() {
    use syn::visit::{self, Visit};
    #[derive(Default)]
    struct Boundary { backend: Vec<String>, calls: Vec<String> }
    impl<'ast> Visit<'ast> for Boundary {
        fn visit_ident(&mut self, ident: &'ast syn::Ident) {
            if matches!(ident.to_string().as_str(), "ext2" | "ext2_errno" | "Ext2Fs"
                | "Ext2Inode" | "FileHandle" | "ext2_handle" | "ino32" | "read_inode"
                | "write_inode" | "write_mount" | "ext2_statfs" | "statfs_pin" | "verify") {
                self.backend.push(ident.to_string());
            }
        }
        fn visit_expr_method_call(&mut self, expr: &'ast syn::ExprMethodCall) {
            self.calls.push(expr.method.to_string());
            visit::visit_expr_method_call(self, expr);
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("kernel/src/syscall");
    let mut boundary = Boundary::default();
    for (file, functions) in [
        ("metadata.rs", &["update", "fifo", "pathname", "by_cwd", "by_fd", "sys_chmod",
            "sys_fchmod", "sys_fchmodat", "sys_chown", "sys_lchown", "sys_fchown", "sys_fchownat"][..]),
        ("fs.rs", &["sys_utimensat", "update_inode_timestamps", "sys_statfs", "sys_fstatfs", "resolved_statfs"][..]),
    ] {
        let parsed = syn::parse_file(&fs::read_to_string(root.join(file)).unwrap()).unwrap();
        for name in functions {
            let f = parsed.items.iter().find_map(|item| match item {
                syn::Item::Fn(f) if f.sig.ident == *name => Some(f), _ => None,
            }).unwrap_or_else(|| panic!("missing {file}::{name}"));
            boundary.visit_item_fn(f);
        }
        for item in &parsed.items {
            if let syn::Item::Fn(f) = item {
                if f.sig.ident.to_string().contains("statfs") { boundary.visit_item_fn(f); }
            }
        }
        // Retiring a syscall's backend helper must not leave it callable elsewhere.
        assert!(!parsed.items.iter().any(|item| matches!(item,
            syn::Item::Fn(f) if f.sig.ident == "ext2_statfs" || f.sig.ident == "statfs_pin")));
    }
    assert!(boundary.backend.is_empty(), "backend names: {}", boundary.backend.join(", "));
    for operation in ["setattr", "statfs"] {
        assert!(boundary.calls.iter().any(|name| name == operation), "attributes must call {operation}");
    }
}

#[derive(Default)]
struct OpenBoundary {
    backend: Vec<String>,
    calls: Vec<String>,
    /// Callee paths of `f(..)` calls, as written: `FileSystem::resize`, `resolve`.
    callees: Vec<String>,
    /// `let name = <path or if/match choosing paths>`: the paths a local may hold.
    selected: Vec<(String, Vec<String>)>,
}
impl OpenBoundary {
    fn of(f: &syn::ItemFn) -> Self {
        use syn::visit::Visit;
        let mut boundary = Self::default();
        boundary.visit_item_fn(f);
        boundary
    }
    /// Called functions; a local holding a selected function stands for each
    /// function it may hold (`let resolve = if .. { resolve_attrs_at } ..; resolve(..)`).
    fn called(&self) -> Vec<String> {
        let mut called = Vec::new();
        for callee in &self.callees {
            match self.selected.iter().find(|(local, _)| local == callee) {
                Some((_, paths)) => called.extend(paths.iter().cloned()),
                None => called.push(callee.clone()),
            }
        }
        called
    }
    fn calls_path(&self, name: &str) -> bool {
        self.called().iter().any(|path| path == name || path.ends_with(&format!("::{name}")))
    }
}
fn path_text(path: &syn::Path) -> String {
    path.segments.iter().map(|s| s.ident.to_string()).collect::<Vec<_>>().join("::")
}
/// The function paths an initializer evaluates to, through if/else and match.
fn selected_paths(expr: &syn::Expr, out: &mut Vec<String>) -> bool {
    fn block(block: &syn::Block, out: &mut Vec<String>) -> bool {
        match block.stmts.last() {
            Some(syn::Stmt::Expr(expr, None)) => selected_paths(expr, out),
            _ => false,
        }
    }
    match expr {
        syn::Expr::Path(path) => { out.push(path_text(&path.path)); true }
        syn::Expr::Paren(inner) => selected_paths(&inner.expr, out),
        syn::Expr::Block(inner) => block(&inner.block, out),
        syn::Expr::If(inner) => block(&inner.then_branch, out)
            && inner.else_branch.as_ref().is_some_and(|(_, other)| selected_paths(other, out)),
        syn::Expr::Match(inner) => inner.arms.iter().all(|arm| selected_paths(&arm.body, out)),
        _ => false,
    }
}
impl<'ast> syn::visit::Visit<'ast> for OpenBoundary {
    fn visit_ident(&mut self, ident: &'ast syn::Ident) {
        if matches!(ident.to_string().as_str(), "ext2" | "ext2_errno" | "Ext2Fs"
            | "Ext2Inode" | "Ext2FileType" | "FileHandle" | "ShrinkTicket"
            | "ino32" | "read_inode" | "lookup_in_dir_bytes" | "create_file"
            | "pin_loaded_inode" | "begin_resize_file_as" | "verify") {
            self.backend.push(ident.to_string());
        }
    }
    fn visit_expr_method_call(&mut self, expr: &'ast syn::ExprMethodCall) {
        self.calls.push(expr.method.to_string());
        syn::visit::visit_expr_method_call(self, expr);
    }
    fn visit_expr_call(&mut self, expr: &'ast syn::ExprCall) {
        // Only a call's callee counts: a path named as a value (a function
        // item bound to a local that no call uses) is not an operation
        // (review of #3531).
        if let syn::Expr::Path(path) = &*expr.func {
            self.callees.push(path_text(&path.path));
        }
        syn::visit::visit_expr_call(self, expr);
    }
    fn visit_local(&mut self, local: &'ast syn::Local) {
        if let (syn::Pat::Ident(name), Some(init)) = (&local.pat, &local.init) {
            let mut paths = Vec::new();
            if init.diverge.is_none() && selected_paths(&init.expr, &mut paths) {
                self.selected.push((name.ident.to_string(), paths));
            }
        }
        syn::visit::visit_local(self, local);
    }
}

/// The open/access half of the boundary over `syscall/fs.rs` source text.
fn open_and_access_check(source: &str) -> Result<(), String> {
    use syn::visit::Visit;
    let parsed = syn::parse_file(source).map_err(|error| error.to_string())?;
    let function = |name: &str| parsed.items.iter().find_map(|item| match item {
        syn::Item::Fn(f) if f.sig.ident == name => Some(f), _ => None,
    }).ok_or_else(|| format!("missing fs.rs::{name}"));
    let mut boundary = OpenBoundary::default();
    for item in &parsed.items {
        if let syn::Item::Fn(f) = item {
            let name = f.sig.ident.to_string();
            if name.starts_with("sys_open") || matches!(name.as_str(),
                "check_open_access" | "open_is_access_checked" | "access_resolved"
                | "sys_access" | "sys_faccessat" | "prepare_open_descriptor") {
                boundary.visit_item_fn(f);
            }
        }
    }
    if !boundary.backend.is_empty() {
        return Err(format!("backend names: {}", boundary.backend.join(", ")));
    }
    for operation in ["getattr", "create_open", "resize"] {
        // A trait method called as `fs.op(..)` or as `FileSystem::op(fs, ..)` (#3346).
        let trait_path = format!("FileSystem::{operation}");
        if !(boundary.calls.iter().any(|name| name == operation) || boundary.calls_path(&trait_path)) {
            return Err(format!("open/access must call {operation}"));
        }
    }
    // Names are resolved by the shared VFS resolver (#3445 removed the open
    // path's own pre-create lookup: create_open rechecks the absent name under
    // mutation exclusion), checked per entry point (review of #3531): open
    // calls resolve_at, and resolve_attrs_at for O_CREAT|O_EXCL; access calls
    // resolve_attrs_at, and sys_access goes through sys_faccessat. A resolver
    // miss must reach the backend through the trait's lookup.
    let open = OpenBoundary::of(function("sys_open_from")?);
    for resolver in ["resolve_at", "resolve_attrs_at"] {
        if !open.calls_path(resolver) {
            return Err(format!("sys_open_from must resolve names through metadata::{resolver}"));
        }
    }
    if !OpenBoundary::of(function("sys_faccessat")?).calls_path("resolve_attrs_at") {
        return Err("sys_faccessat must resolve names through metadata::resolve_attrs_at".into());
    }
    if !OpenBoundary::of(function("sys_access")?).calls_path("sys_faccessat") {
        return Err("sys_access must go through sys_faccessat".into());
    }
    Ok(())
}

fn open_source() -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("kernel/src/syscall/fs.rs")).unwrap()
}

/// Apply one exact edit to real source; the needle must be present once.
fn mutate(source: &str, needle: &str, replacement: &str) -> String {
    assert_eq!(source.matches(needle).count(), 1, "mutation needle not found once: {needle}");
    source.replacen(needle, replacement, 1)
}

#[test]
fn open_truncate_resize_function_item_is_rejected() {
    // Review of #3531: naming `resize` as a function item is not a truncate.
    let mutated = mutate(&open_source(),
        "if let Err(error) = FileSystem::resize(fs.as_ref(), &node, 0, cred.euid != 0, &|_| Ok(())) {\n                return SyscallResult::Err(error.into());\n            }",
        "let _resize = <dyn FileSystem as FileSystem>::resize;");
    assert_eq!(open_and_access_check(&mutated), Err("open/access must call resize".into()),
        "an uncalled FileSystem::resize item must fail the resize check");
}

#[test]
fn faccessat_with_another_resolver_is_rejected() {
    // Review of #3531: sys_faccessat switching resolvers while sys_open_from
    // still names both must fail.
    let mutated = mutate(&open_source(),
        "super::metadata::resolve_attrs_at(dirfd, &path, flags & AT_SYMLINK_NOFOLLOW == 0, &cred)",
        "super::metadata::resolve_at(dirfd, &path, flags & AT_SYMLINK_NOFOLLOW == 0, &cred)");
    assert_eq!(open_and_access_check(&mutated),
        Err("sys_faccessat must resolve names through metadata::resolve_attrs_at".into()),
        "sys_faccessat without resolve_attrs_at must fail the per-function resolver check");
}

#[test]
fn open_and_access_use_the_trait() {
    use syn::visit::Visit;
    type Boundary = OpenBoundary;

    if let Err(error) = open_and_access_check(&open_source()) {
        panic!("{error}");
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("kernel/src");
    let path_cache = syn::parse_file(&fs::read_to_string(root.join("fs/vfs/path_cache.rs")).unwrap()).unwrap();
    let uncached = path_cache.items.iter().find_map(|item| match item {
        syn::Item::Fn(f) if f.sig.ident == "uncached" => Some(f),
        _ => None,
    }).expect("path_cache must keep its uncached backend lookup");
    let mut miss = Boundary::default();
    miss.visit_item_fn(uncached);
    assert!(miss.backend.is_empty(), "path_cache miss names the backend: {}", miss.backend.join(", "));
    assert!(miss.calls.iter().any(|name| name == "lookup_open"),
        "a path_cache miss must look the name up through FileSystem::lookup_open");
    // The create-open primitive must prepare the VNode before publication,
    // rather than compose create followed by a fallible open of the new name.
    let adapter = syn::parse_file(&fs::read_to_string(root.join("fs/ext2/adapter.rs")).unwrap()).unwrap();
    let method = adapter.items.iter().find_map(|item| {
        let syn::Item::Impl(i) = item else { return None; };
        i.items.iter().find_map(|item| match item {
            syn::ImplItem::Fn(f) if f.sig.ident == "create_open" => Some(f), _ => None,
        })
    }).expect("adapter must provide atomic create_open");
    let mut prepare = Boundary::default();
    prepare.visit_block(&method.block);
    assert!(prepare.calls.iter().any(|name| name == "create_node_prepared"),
        "create_open must prepare its open state before publishing the name");
    assert!(!prepare.calls.iter().any(|name| name == "open"),
        "create_open must use the inode it prepares, without a second open");
}

#[test]
fn link_and_rename_use_the_trait() {
    use syn::visit::{self, Visit};

    #[derive(Default)]
    struct Boundary { backend: Vec<String>, link: bool, rename: bool }
    impl<'ast> Visit<'ast> for Boundary {
        fn visit_ident(&mut self, ident: &'ast syn::Ident) {
            if matches!(ident.to_string().as_str(), "ext2" | "ext2_errno" | "RenameError"
                | "FileType" | "read_inode" | "lookup_in_dir" | "link_in_dir" | "verify") {
                self.backend.push(ident.to_string());
            }
        }
        fn visit_expr_method_call(&mut self, expr: &'ast syn::ExprMethodCall) {
            self.link |= expr.method == "link";
            self.rename |= expr.method == "rename";
            visit::visit_expr_method_call(self, expr);
        }
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("kernel/src/syscall/fs.rs");
    let parsed = syn::parse_file(&fs::read_to_string(path).unwrap()).unwrap();
    let mut boundary = Boundary::default();
    for name in ["sys_link_from", "sys_rename_from", "sys_linkat", "sys_renameat", "sys_renameat2"] {
        let function = parsed.items.iter().find_map(|item| match item {
            syn::Item::Fn(f) if f.sig.ident == name => Some(f), _ => None,
        });
        if let Some(function) = function {
            boundary.visit_item_fn(function);
        } else {
            assert_eq!(name, "sys_renameat2", "missing fs.rs::{name}");
        }
    }
    assert!(boundary.backend.is_empty(), "backend names: {}", boundary.backend.join(", "));
    assert!(boundary.link && boundary.rename, "link and rename must call the filesystem trait");
}

#[test]
fn unix_socket_names_use_the_trait() {
    use syn::visit::Visit;

    #[derive(Default)]
    struct BackendNames(Vec<String>);
    impl<'ast> Visit<'ast> for BackendNames {
        fn visit_ident(&mut self, ident: &'ast syn::Ident) {
            if matches!(ident.to_string().as_str(),
                "ext2" | "FileHandle" | "read_inode"
                | "create_node_prepared" | "pin_loaded_inode")
            {
                self.0.push(ident.to_string());
            }
        }
    }

    let source = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("kernel/src/socket/unix_ns.rs")).unwrap();
    let parsed = syn::parse_file(&source).unwrap();
    let mut names = BackendNames::default();
    names.visit_file(&parsed);
    assert!(names.0.is_empty(), "unix_ns.rs names {}", names.0.join(", "));
}

fn visit(directory: &Path, ext2_dir: &Path, tally: &mut Vec<(PathBuf, usize)>) {
    for entry in fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("read directory {}: {error}", directory.display()))
    {
        let path = entry.expect("read directory entry").path();
        if path == ext2_dir {
            continue;
        }
        if path.is_dir() {
            visit(&path, ext2_dir, tally);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            let source = fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
            // The boot-test-only re-export bridges a backend's deterministic
            // race oracle into the boot profile. The production ceiling
            // still applies to unguarded re-exports.
            let source = if path == ext2_dir.with_file_name("mod.rs") {
                source.replacen(
                    "#[cfg(feature = \"ext2_lock_race\")]\npub use ext2::lock_race::run_ext2_lock_race_leg;",
                    "",
                    1,
                )
            } else {
                source
            };
            let count = source
                .lines()
                .filter(|line| line.contains("fs::ext2") || line.contains("ext2::"))
                .count();
            if count > 0 {
                tally.push((path, count));
            }
        }
    }
}

#[test]
fn ext2_references_outside_ext2_stay_under_ceiling() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let kernel = root.join("kernel/src");
    let mut tally = Vec::new();
    visit(&kernel, &kernel.join("fs/ext2"), &mut tally);
    tally.sort();
    let total: usize = tally.iter().map(|(_, count)| count).sum();
    let details = tally
        .iter()
        .map(|(path, count)| format!("{}: {count}", path.strip_prefix(root).unwrap().display()))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        total <= CEILING,
        "ext2 references outside fs/ext2: {total} lines (ceiling {CEILING})\n{details}"
    );
}

#[test]
fn read_side_callers_take_errno() {
    use syn::visit::{self, Visit};

    fn error_value(expr: &syn::Expr) -> bool {
        matches!(expr, syn::Expr::Path(path) if path.path.get_ident().is_some_and(
            |name| matches!(name.to_string().as_str(), "e" | "err" | "error" | "errno")
        ))
    }
    fn string(expr: &syn::Expr) -> bool {
        matches!(expr, syn::Expr::Lit(lit) if matches!(lit.lit, syn::Lit::Str(_)))
    }
    #[derive(Default)]
    struct Boundary {
        violations: Vec<&'static str>,
    }
    impl<'ast> Visit<'ast> for Boundary {
        fn visit_expr_call(&mut self, expr: &'ast syn::ExprCall) {
            if matches!(&*expr.func, syn::Expr::Path(path)
                if path.path.segments.last().is_some_and(|part| part.ident == "fs_errno"))
            {
                self.violations.push("fs_errno call");
            }
            visit::visit_expr_call(self, expr);
        }
        fn visit_expr_method_call(&mut self, expr: &'ast syn::ExprMethodCall) {
            if expr.method == "contains" && error_value(&expr.receiver)
                && expr.args.first().is_some_and(string)
            {
                self.violations.push("error.contains(string)");
            }
            visit::visit_expr_method_call(self, expr);
        }
        fn visit_expr_binary(&mut self, expr: &'ast syn::ExprBinary) {
            if matches!(expr.op, syn::BinOp::Eq(_))
                && ((error_value(&expr.left) && string(&expr.right))
                    || (string(&expr.left) && error_value(&expr.right)))
            {
                self.violations.push("error == string");
            }
            visit::visit_expr_binary(self, expr);
        }
        fn visit_expr_path(&mut self, expr: &'ast syn::ExprPath) {
            // Passing the mapper to map_err is a call at the ext2 boundary too.
            if expr.path.segments.last().is_some_and(|part| part.ident == "fs_errno") {
                self.violations.push("fs_errno mapper");
            }
            visit::visit_expr_path(self, expr);
        }
    }

    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut violations = Vec::new();
    for file in ["fs/namei.rs", "syscall/metadata.rs", "syscall/mmap.rs", "syscall/fifo.rs"] {
        let source = fs::read_to_string(root.join("kernel/src").join(file)).unwrap();
        let mut boundary = Boundary::default();
        boundary.visit_file(&syn::parse_file(&source).unwrap());
        for violation in boundary.violations {
            violations.push(format!("{file}: {violation}"));
        }
    }
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}


#[test]
fn no_ext2_error_strings_above_ext2() {
    use syn::visit::{self, Visit};

    // These strings belong to other subsystems, not the ext2 error boundary.
    // Each exemption names its producer's consumer and the exact string tested.
    const NON_EXT2: &[(&str, &str, &str)] = &[
        ("syscall/handlers.rs", "write_with_limit", "out of memory"), // user-buffer copy
        ("gpu/mod.rs", "native_spans", "native crossing upload backing allocation"),
        ("gpu/mod.rs", "submit_stream", "native crossing allocation"),
        ("drivers/virtio/block_mmio.rs", "test_invalid_sector", "Sector out of range"),
        ("gpu/gk208/gr/channel.rs", "issue_words", "GR control stream not consumed; backing retained"),
        // The census's own text-allocation failure, kept apart from registry errors (#3354).
        ("gpu/gk208/resource.rs", "try_ownership_census", "native ownership census allocation"),
    ];

    fn error_value(expr: &syn::Expr) -> bool {
        match expr {
            syn::Expr::Path(path) => path.path.get_ident().is_some_and(|name| {
                matches!(name.to_string().as_str(), "e" | "err" | "error" | "errno")
                    || name.to_string().ends_with("_error")
                    || name.to_string().ends_with("_err")
            }),
            syn::Expr::Paren(expr) => error_value(&expr.expr),
            syn::Expr::Reference(expr) => error_value(&expr.expr),
            syn::Expr::Unary(expr) => error_value(&expr.expr),
            _ => false,
        }
    }
    fn string(expr: &syn::Expr, constants: &std::collections::BTreeMap<String, String>) -> Option<String> {
        match expr {
            syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(text), .. }) => Some(text.value()),
            syn::Expr::Path(path) => constants.get(&path.path.segments.last()?.ident.to_string()).cloned(),
            syn::Expr::Paren(expr) => string(&expr.expr, constants),
            syn::Expr::Reference(expr) => string(&expr.expr, constants),
            _ => None,
        }
    }
    #[derive(Default)]
    struct Constants(std::collections::BTreeMap<String, String>);
    impl<'ast> Visit<'ast> for Constants {
        fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
            if let Some(text) = string(&item.expr, &self.0) {
                self.0.insert(item.ident.to_string(), text);
            }
            visit::visit_item_const(self, item);
        }
    }
    struct Boundary<'a> {
        file: &'a str,
        constants: &'a std::collections::BTreeMap<String, String>,
        function: String,
        ext2: bool,
        violations: &'a mut Vec<String>,
    }
    impl Boundary<'_> {
        fn check(&mut self, literal: String) {
            if !self.ext2 && !NON_EXT2.iter().any(|&(file, function, text)| {
                file == self.file && function == self.function && text == literal
            }) {
                self.violations.push(format!("{}::{}: error string {literal:?}", self.file, self.function));
            }
        }
    }
    impl<'ast> Visit<'ast> for Boundary<'_> {
        fn visit_ident(&mut self, ident: &'ast syn::Ident) {
            if ident == "fs_errno" {
                self.violations.push(format!("{}: fs_errno definition or use", self.file));
            }
        }
        fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
            let old = std::mem::replace(&mut self.function, item.sig.ident.to_string());
            visit::visit_item_fn(self, item);
            self.function = old;
        }
        fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
            let old = std::mem::replace(&mut self.function, item.sig.ident.to_string());
            visit::visit_impl_item_fn(self, item);
            self.function = old;
        }
        fn visit_expr_method_call(&mut self, expr: &'ast syn::ExprMethodCall) {
            if ["contains", "starts_with", "ends_with"].iter().any(|method| expr.method == method) && error_value(&expr.receiver) {
                if let Some(text) = expr.args.first().and_then(|arg| string(arg, self.constants)) { self.check(text); }
            }
            visit::visit_expr_method_call(self, expr);
        }
        fn visit_expr_binary(&mut self, expr: &'ast syn::ExprBinary) {
            if matches!(expr.op, syn::BinOp::Eq(_)) {
                if error_value(&expr.left) {
                    if let Some(text) = string(&expr.right, self.constants) { self.check(text); }
                }
                if error_value(&expr.right) {
                    if let Some(text) = string(&expr.left, self.constants) { self.check(text); }
                }
            }
            visit::visit_expr_binary(self, expr);
        }
    }
    fn walk(directory: &Path, kernel: &Path, constants: &Constants, violations: &mut Vec<String>) {
        let mut entries = fs::read_dir(directory).unwrap().map(|e| e.unwrap().path()).collect::<Vec<_>>();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                walk(&path, kernel, constants, violations);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                let file = path.strip_prefix(kernel).unwrap().to_str().unwrap();
                let source = fs::read_to_string(&path).unwrap();
                let parsed = syn::parse_file(&source).unwrap_or_else(|e| panic!("{file}: {e}"));
                let mut local = Constants(constants.0.clone());
                local.visit_file(&parsed);
                Boundary { file, constants: &local.0, function: String::new(), ext2: file.starts_with("fs/ext2/"), violations }
                    .visit_file(&parsed);
            }
        }
    }
    let kernel = Path::new(env!("CARGO_MANIFEST_DIR")).join("kernel/src");
    let mut violations = Vec::new();
    let mut constants = Constants::default();
    constants.visit_file(&syn::parse_file(&fs::read_to_string(kernel.join("fs/ext2/mod.rs")).unwrap()).unwrap());
    walk(&kernel, &kernel, &constants, &mut violations);
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

#[test]
fn inode_numbers_above_ext2_are_u64() {
    use syn::visit::{self, Visit};

    fn integer(ty: &syn::Type, name: &str) -> bool {
        matches!(ty, syn::Type::Path(path) if path.path.is_ident(name))
    }
    fn inode_name(name: &str) -> bool {
        matches!(name, "ino" | "inode_num" | "inode_number" | "parent_ino")
    }
    #[derive(Default)]
    struct Boundary(Vec<String>);
    impl<'ast> Visit<'ast> for Boundary {
        fn visit_field(&mut self, field: &'ast syn::Field) {
            if field.ident.as_ref().is_some_and(|id| inode_name(&id.to_string()))
                && integer(&field.ty, "u32")
            {
                self.0.push("u32 inode field".into());
            }
            visit::visit_field(self, field);
        }
        fn visit_pat_type(&mut self, pat: &'ast syn::PatType) {
            if matches!(&*pat.pat, syn::Pat::Ident(id) if inode_name(&id.ident.to_string()))
                && integer(&pat.ty, "u32")
            {
                self.0.push("u32 inode parameter".into());
            }
            visit::visit_pat_type(self, pat);
        }
        fn visit_expr_cast(&mut self, cast: &'ast syn::ExprCast) {
            if integer(&cast.ty, "u32") {
                let inode = match &*cast.expr {
                    syn::Expr::Path(path) => path.path.segments.last().is_some_and(|id| inode_name(&id.ident.to_string())),
                    syn::Expr::Field(field) => matches!(&field.member, syn::Member::Named(id) if inode_name(&id.to_string()) || id == "inode"),
                    _ => false,
                };
                if inode { self.0.push("unchecked inode narrowing".into()); }
            }
            visit::visit_expr_cast(self, cast);
        }
    }
    fn walk(directory: &Path, violations: &mut Vec<String>) {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.ends_with("fs/ext2") { continue; }
            if path.is_dir() { walk(&path, violations); }
            else if path.extension().is_some_and(|ext| ext == "rs") {
                let mut boundary = Boundary::default();
                boundary.visit_file(&syn::parse_file(&fs::read_to_string(&path).unwrap()).unwrap());
                for error in boundary.0 { violations.push(format!("{}: {error}", path.display())); }
            }
        }
    }
    let kernel = Path::new(env!("CARGO_MANIFEST_DIR")).join("kernel/src");
    let source = fs::read_to_string(kernel.join("fs/namei.rs")).unwrap();
    let parsed = syn::parse_file(&source).unwrap();
    let target = parsed.items.iter().find_map(|item| match item {
        syn::Item::Enum(item) if item.ident == "Target" => Some(item),
        _ => None,
    }).unwrap();
    let mut violations = Vec::new();
    for (variant, field) in [("Inode", "ino"), ("Absent", "parent")] {
        let ty = &target.variants.iter().find(|v| v.ident == variant).unwrap()
            .fields.iter().find(|f| f.ident.as_ref().is_some_and(|id| id == field)).unwrap().ty;
        if !integer(ty, "u64") { violations.push(format!("Target::{variant}.{field} must be u64")); }
    }
    walk(&kernel, &mut violations);
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

#[test]
fn home_prefix_helpers_stay_in_ext2() {
    fn walk(directory: &Path, violations: &mut Vec<String>) {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.ends_with("fs/ext2") { continue; }
            if path.is_dir() { walk(&path, violations); }
            else if path.extension().is_some_and(|ext| ext == "rs") {
                let source = fs::read_to_string(&path).unwrap();
                for (line, text) in source.lines().enumerate() {
                    if text.contains("strip_home_prefix") || text.contains("is_home_path") {
                        violations.push(format!("{}:{}: {text}", path.display(), line + 1));
                    }
                }
            }
        }
    }
    let mut violations = Vec::new();
    walk(&Path::new(env!("CARGO_MANIFEST_DIR")).join("kernel/src"), &mut violations);
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

#[test]
fn namei_enters_mounts_only_through_the_table() {
    use syn::visit::{self, Visit};
    #[derive(Default)]
    struct Names(Vec<String>);
    impl<'ast> Visit<'ast> for Names {
        fn visit_arm(&mut self, arm: &'ast syn::Arm) {
            struct Pattern<'a>(&'a mut Vec<String>);
            impl<'ast> Visit<'ast> for Pattern<'_> {
                fn visit_lit_byte_str(&mut self, literal: &'ast syn::LitByteStr) {
                    if matches!(literal.value().as_slice(), b"home" | b"dev" | b"proc") {
                        self.0.push(format!("mount-name match arm: {:?}", literal.value()));
                    }
                }
            }
            Pattern(&mut self.0).visit_pat(&arm.pat);
            visit::visit_arm(self, arm);
        }
    }
    let source = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("kernel/src/fs/namei.rs")).unwrap();
    let mut names = Names::default();
    names.visit_file(&syn::parse_file(&source).unwrap());
    assert!(!source.contains("ufs::covering"), "namei calls the separate ufs cover lookup");
    assert!(names.0.is_empty(), "{}", names.0.join("\n"));
}

#[test]
fn open_file_descriptions_hold_vnodes() {
    use syn::visit::{self, Visit};

    fn structure<'a>(file: &'a syn::File, name: &str) -> &'a syn::ItemStruct {
        file.items.iter().find_map(|item| match item {
            syn::Item::Struct(item) if item.ident == name => Some(item),
            _ => None,
        }).unwrap_or_else(|| panic!("missing struct {name}"))
    }
    fn named(ty: &syn::Type, name: &str) -> bool {
        matches!(ty, syn::Type::Path(path) if path.path.segments.last().is_some_and(|p| p.ident == name))
    }
    #[derive(Default)]
    struct Handles(bool);
    impl<'ast> Visit<'ast> for Handles {
        fn visit_type_path(&mut self, path: &'ast syn::TypePath) {
            self.0 |= path.path.segments.iter().any(|p| p.ident == "FileHandle");
            visit::visit_type_path(self, path);
        }
    }

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("kernel/src");
    let fd = syn::parse_file(&fs::read_to_string(root.join("ipc/fd.rs")).unwrap()).unwrap();
    let vfs = syn::parse_file(&fs::read_to_string(root.join("fs/vfs/file.rs")).unwrap()).unwrap();
    let open = structure(&vfs, "OpenFile");
    for name in ["RegularFile", "DirectoryFile"] {
        let description = structure(&fd, name);
        assert!(description.fields.iter().any(|f| named(&f.ty, "OpenFile")),
            "{name} must retain an OpenFile");
        let mut handles = Handles::default();
        handles.visit_item_struct(description);
        handles.visit_item_struct(open);
        assert!(!handles.0, "{name} must not hold a FileHandle field");
        assert!(open.fields.iter().any(|field| {
            let syn::Type::Path(path) = &field.ty else { return false; };
            let Some(arc) = path.path.segments.last() else { return false; };
            let syn::PathArguments::AngleBracketed(args) = &arc.arguments else { return false; };
            arc.ident == "Arc" && args.args.len() == 1
                && matches!(args.args.first(), Some(syn::GenericArgument::Type(ty)) if named(ty, "VNode"))
        }), "{name}'s OpenFile must hold Arc<VNode>");
    }
}

#[test]
fn open_file_read_syscalls_use_the_trait() {
    use syn::visit::Visit;

    #[derive(Default)]
    struct BackendNames(Vec<String>);
    impl<'ast> Visit<'ast> for BackendNames {
        fn visit_ident(&mut self, ident: &'ast syn::Ident) {
            if matches!(ident.to_string().as_str(),
                "ext2" | "ext2_handle" | "FileHandle" | "Mount" | "read_inode"
                | "read_file_range" | "sync_range" | "root_fs_read" | "home_fs_read" | "home_mount_id"
                | "read_file_range_coherent" | "get_ext2_file_size_for_handle"
                | "load_ext2_inode_stat_for_handle" | "load_ext2_inode_stat_for_mount"
                | "update_read_atime")
            {
                self.0.push(ident.to_string());
            }
        }
    }

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("kernel/src/syscall");
    let mut violations = Vec::new();
    for (file, functions) in [
        ("handlers.rs", ["sys_read", "sys_pread64"]),
        ("fs.rs", ["sys_lseek", "sys_fstat"]),
    ] {
        let parsed = syn::parse_file(&fs::read_to_string(root.join(file)).unwrap()).unwrap();
        for name in functions {
            let function = parsed.items.iter().find_map(|item| match item {
                syn::Item::Fn(function) if function.sig.ident == name => Some(function),
                _ => None,
            }).unwrap_or_else(|| panic!("missing {file}::{name}"));
            let mut names = BackendNames::default();
            names.visit_block(&function.block);
            for backend in names.0 {
                violations.push(format!("{file}::{name} names {backend}"));
            }
        }
    }
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

#[test]
fn open_file_write_syscalls_use_the_trait() {
    use syn::visit::Visit;

    #[derive(Default)]
    struct BackendNames(Vec<String>);
    impl<'ast> Visit<'ast> for BackendNames {
        fn visit_ident(&mut self, ident: &'ast syn::Ident) {
            if matches!(ident.to_string().as_str(),
                "ext2" | "ext2_handle" | "FileHandle" | "Mount" | "read_inode"
                | "read_file_range" | "sync_range" | "root_fs_write" | "home_fs_write" | "home_mount_id"
                | "write_file_range_as" | "wait_for_inode")
            {
                self.0.push(ident.to_string());
            }
        }
    }

    let source = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("kernel/src/syscall/handlers.rs")).unwrap();
    let parsed = syn::parse_file(&source).unwrap();
    let mut violations = Vec::new();
    // sys_write and write_vector share the write_with_limit implementation.
    for name in ["sys_write", "write_with_limit", "sys_pwrite64"] {
        let function = parsed.items.iter().find_map(|item| match item {
            syn::Item::Fn(function) if function.sig.ident == name => Some(function),
            _ => None,
        }).unwrap_or_else(|| panic!("missing handlers.rs::{name}"));
        let mut names = BackendNames::default();
        names.visit_block(&function.block);
        for backend in names.0 {
            violations.push(format!("handlers.rs::{name} names {backend}"));
        }
    }
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

#[test]
fn directory_and_sync_syscalls_use_the_trait() {
    use syn::visit::Visit;

    #[derive(Default)]
    struct BackendNames(Vec<String>);
    impl<'ast> Visit<'ast> for BackendNames {
        fn visit_ident(&mut self, ident: &'ast syn::Ident) {
            if matches!(ident.to_string().as_str(),
                "ext2" | "ext2_handle" | "FileHandle" | "Mount" | "read_inode"
                | "read_file_range" | "sync_range" | "read_mount" | "write_mount" | "raw_entries" | "read_directory"
                | "check_shrink" | "ext2_fd_info" | "resize_inode")
            {
                self.0.push(ident.to_string());
            }
        }
    }

    let source = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("kernel/src/syscall/fs.rs")).unwrap();
    let parsed = syn::parse_file(&source).unwrap();
    let mut violations = Vec::new();
    for name in ["sys_getdents64", "sys_fsync", "sys_ftruncate"] {
        let function = parsed.items.iter().find_map(|item| match item {
            syn::Item::Fn(function) if function.sig.ident == name => Some(function),
            _ => None,
        }).unwrap_or_else(|| panic!("missing fs.rs::{name}"));
        let mut names = BackendNames::default();
        names.visit_block(&function.block);
        for backend in names.0 {
            violations.push(format!("fs.rs::{name} names {backend}"));
        }
    }
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

#[test]
fn write_signals_only_for_rejected_fsize() {
    use syn::visit::{self, Visit};
    struct Signals { success: bool, bad: Vec<String> }
    impl<'ast> Visit<'ast> for Signals {
        fn visit_arm(&mut self, arm: &'ast syn::Arm) {
            let old = self.success;
            if matches!(&arm.pat, syn::Pat::TupleStruct(p) if p.path.is_ident("Ok")) {
                self.success = true;
            }
            visit::visit_arm(self, arm);
            self.success = old;
        }
        fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
            if matches!(&*call.func, syn::Expr::Path(p) if p.path.segments.last().unwrap().ident == "signal_fsize") && self.success {
                self.bad.push("successful writes must not signal SIGXFSZ".into());
            }
            visit::visit_expr_call(self, call);
        }
        fn visit_expr_binary(&mut self, expr: &'ast syn::ExprBinary) {
            if matches!(&*expr.right, syn::Expr::Path(p) if p.path.segments.last().unwrap().ident == "EFBIG") {
                self.bad.push("filesystem EFBIG must not imply SIGXFSZ".into());
            }
            visit::visit_expr_binary(self, expr);
        }
    }
    let source = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("kernel/src/syscall/handlers.rs")).unwrap();
    let parsed = syn::parse_file(&source).unwrap();
    let mut signals = Signals { success: false, bad: Vec::new() };
    for item in &parsed.items {
        if let syn::Item::Fn(f) = item {
            if f.sig.ident == "write_with_limit" || f.sig.ident == "sys_pwrite64" {
                signals.visit_block(&f.block);
            }
        }
    }
    assert!(signals.bad.is_empty(), "{}", signals.bad.join("\n"));
}

#[test]
fn getdents_collects_a_batch_in_one_backend_traversal() {
    use syn::visit::{self, Visit};
    #[derive(Default)]
    struct Traversal { loops: usize, calls: usize }
    impl<'ast> Visit<'ast> for Traversal {
        fn visit_expr_loop(&mut self, expr: &'ast syn::ExprLoop) {
            self.loops += 1;
            visit::visit_expr_loop(self, expr);
            self.loops -= 1;
        }
        fn visit_expr_method_call(&mut self, expr: &'ast syn::ExprMethodCall) {
            // Both OpenFile entry points count as a directory traversal.
            if expr.method == "dirents" || expr.method == "dirent_names" {
                self.calls += 1;
                assert_eq!(self.loops, 0, "getdents must not restart traversal per entry");
                let Some(syn::Expr::Reference(r)) = expr.args.last() else { panic!("missing sink") };
                let syn::Expr::Closure(c) = &*r.expr else { panic!("missing sink closure") };
                assert_eq!(c.inputs.len(), 2, "sink needs each entry's next cookie");
            }
            visit::visit_expr_method_call(self, expr);
        }
    }
    let source = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("kernel/src/syscall/fs.rs")).unwrap();
    let parsed = syn::parse_file(&source).unwrap();
    let f = parsed.items.iter().find_map(|i| match i {
        syn::Item::Fn(f) if f.sig.ident == "sys_getdents64" => Some(f), _ => None
    }).unwrap();
    let mut traversal = Traversal::default();
    traversal.visit_block(&f.block);
    assert_eq!(traversal.calls, 1);
}

#[test]
fn remove_syscalls_use_the_trait() {
    use syn::visit::Visit;

    #[derive(Default)]
    struct BackendNames(Vec<String>);
    impl<'ast> Visit<'ast> for BackendNames {
        fn visit_ident(&mut self, ident: &'ast syn::Ident) {
            if matches!(ident.to_string().as_str(),
                "ext2" | "ext2_errno" | "Ext2Inode" | "read_inode"
                | "lookup_in_dir_bytes" | "unlink_in_dir" | "remove_directory_in"
                | "write_removal")
            {
                self.0.push(ident.to_string());
            }
        }
    }

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("kernel/src/syscall");
    let parsed = syn::parse_file(&fs::read_to_string(root.join("fs.rs")).unwrap()).unwrap();
    let mut violations = Vec::new();
    for name in ["sys_unlink_from", "sys_rmdir_from", "sys_unlinkat", "remove_entry"] {
        let function = parsed.items.iter().find_map(|item| match item {
            syn::Item::Fn(function) if function.sig.ident == name => Some(function),
            _ => None,
        }).unwrap_or_else(|| panic!("missing fs.rs::{name}"));
        let mut names = BackendNames::default();
        names.visit_item_fn(function);
        for backend in names.0 {
            violations.push(format!("fs.rs::{name} names {backend}"));
        }
    }
    let policy = syn::parse_file(&fs::read_to_string(root.join("fifo_policy.rs")).unwrap()).unwrap();
    let mut names = BackendNames::default();
    names.visit_file(&policy);
    for backend in names.0 {
        violations.push(format!("fifo_policy.rs names {backend}"));
    }
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

#[test]
fn create_syscalls_use_the_trait() {
    use syn::visit::Visit;

    #[derive(Default)]
    struct BackendNames(Vec<String>);
    impl<'ast> Visit<'ast> for BackendNames {
        fn visit_ident(&mut self, ident: &'ast syn::Ident) {
            let name = ident.to_string();
            if matches!(name.as_str(),
                "ext2" | "ext2_errno" | "read_inode" | "lookup_in_dir_bytes" | "create_node")
                || name.starts_with("create_directory") || name.starts_with("create_symlink")
            {
                self.0.push(name);
            }
        }
    }

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("kernel/src/syscall");
    let mut violations = Vec::new();
    for (file, functions) in [
        ("fs.rs", &["sys_mkdir_from", "sys_symlink_from"][..]),
        ("fifo.rs", &["mknodat_path"][..]),
    ] {
        let parsed = syn::parse_file(&fs::read_to_string(root.join(file)).unwrap()).unwrap();
        for name in functions {
            let function = parsed.items.iter().find_map(|item| match item {
                syn::Item::Fn(function) if function.sig.ident == *name => Some(function),
                _ => None,
            }).unwrap_or_else(|| panic!("missing {file}::{name}"));
            let mut names = BackendNames::default();
            names.visit_item_fn(function);
            for backend in names.0 {
                violations.push(format!("{file}::{name} names {backend}"));
            }
        }
    }
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

#[test]
fn file_mappings_use_the_trait() {
    use syn::visit::{self, Visit};

    #[derive(Default)]
    struct Boundary { backend: Vec<String>, writeback: bool }
    impl<'ast> Visit<'ast> for Boundary {
        fn visit_ident(&mut self, ident: &'ast syn::Ident) {
            if matches!(ident.to_string().as_str(),
                "ext2" | "FileHandle" | "DataFile" | "Ext2Fs" | "request_map_eviction"
                | "ino32" | "read_mount" | "write_mount" | "ext2_handle")
            {
                self.backend.push(ident.to_string());
            }
        }
        fn visit_expr_method_call(&mut self, expr: &'ast syn::ExprMethodCall) {
            self.writeback |= expr.method == "writeback_pages";
            visit::visit_expr_method_call(self, expr);
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("kernel/src");
    for file in ["memory/file_map.rs", "syscall/mmap.rs"] {
        let parsed = syn::parse_file(&fs::read_to_string(root.join(file)).unwrap()).unwrap();
        let mut boundary = Boundary::default();
        boundary.visit_file(&parsed);
        assert!(boundary.backend.is_empty(), "{file} names {}", boundary.backend.join(", "));
        if file == "memory/file_map.rs" {
            assert!(boundary.writeback, "file_map must call writeback_pages");
        }
    }
}

#[test]
fn exec_loads_through_the_trait() {
    use syn::visit::{self, Visit};
    #[derive(Default)]
    struct Boundary { backend: Vec<String>, loads: usize, calls: Vec<String> }
    impl<'ast> Visit<'ast> for Boundary {
        fn visit_ident(&mut self, ident: &'ast syn::Ident) {
            if matches!(ident.to_string().as_str(), "ext2" | "ino32" | "Ext2Fs"
                | "read_inode" | "root_fs_read" | "read_exclusive" | "exec_attrs"
                | "read_file_content_coherent" | "read_file_content_coherent_unless") {
                self.backend.push(ident.to_string());
            }
        }
        fn visit_expr_call(&mut self, expr: &'ast syn::ExprCall) {
            if matches!(&*expr.func, syn::Expr::Path(p)
                if p.path.segments.last().is_some_and(|p| p.ident == "load_image")) {
                self.loads += 1;
            }
            visit::visit_expr_call(self, expr);
        }
        fn visit_expr_method_call(&mut self, expr: &'ast syn::ExprMethodCall) {
            self.calls.push(expr.method.to_string());
            visit::visit_expr_method_call(self, expr);
        }
    }
    // A source root lets the same guard judge unchanged main before implementation.
    let root = std::env::var_os("BREENIX_EXEC_SOURCE_ROOT").map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR"))).join("kernel/src");
    let mut problems = Vec::new();
    for (file, names) in [
        ("boot/init_image.rs", &["read_program_image"][..]),
        ("arch_impl/aarch64/syscall_entry.rs", &["load_elf_from_ext2"][..]),
        ("syscall/handlers.rs", &["load_elf_from_ext2"][..]),
        ("main_aarch64.rs", &["read_init_from_ext2", "load_test_binaries_from_ext2"][..]),
    ] {
        let parsed = syn::parse_file(&fs::read_to_string(root.join(file)).unwrap()).unwrap();
        for name in names {
            let f = parsed.items.iter().find_map(|i| match i {
                syn::Item::Fn(f) if f.sig.ident == *name => Some(f), _ => None,
            }).unwrap_or_else(|| panic!("missing {file}::{name}"));
            let mut b = Boundary::default();
            b.visit_block(&f.block);
            if !b.backend.is_empty() || b.loads == 0 {
                problems.push(format!("{file}::{name}: backend={:?}, load_image calls={}", b.backend, b.loads));
            }
        }
        if file == "syscall/handlers.rs" {
            for item in &parsed.items {
                if let syn::Item::Use(u) = item {
                    let mut b = Boundary::default();
                    b.visit_item_use(u);
                    if b.backend.iter().any(|name| name == "ino32") {
                        problems.push("handlers retains ino32 import".into());
                    }
                }
            }
        }
    }
    assert!(problems.is_empty(), "exec backend boundary:\n{}", problems.join("\n"));
    let parsed = syn::parse_file(&fs::read_to_string(root.join("fs/vfs/exec.rs")).unwrap()).unwrap();
    let mut b = Boundary::default();
    b.visit_file(&parsed);
    assert!(b.backend.is_empty(), "shared exec names {:?}", b.backend);
    for operation in ["getattr", "read", "mapping_io", "may_change_exec_image", "block_mapping_bindings"] {
        assert!(b.calls.iter().any(|call| call == operation), "exec must use {operation}");
    }
    let mmap = syn::parse_file(&fs::read_to_string(root.join("syscall/mmap.rs")).unwrap()).unwrap();
    let f = mmap.items.iter().find_map(|i| match i {
        syn::Item::Fn(f) if f.sig.ident == "map_file" => Some(f), _ => None,
    }).expect("map_file publication");
    let mut b = Boundary::default();
    b.visit_block(&f.block);
    assert!(b.calls.iter().any(|call| call == "allow_mapping_binding"),
        "mmap publication must share the exec binding gate");

}

#[test]
fn descriptors_hold_vnodes() {
    use syn::visit::Visit;
    #[derive(Default)]
    struct Boundary(Vec<String>);
    impl<'ast> Visit<'ast> for Boundary {
        fn visit_ident(&mut self, ident: &'ast syn::Ident) {
            if matches!(ident.to_string().as_str(), "ext2" | "ext2_errno" | "Ext2Fs"
                | "Ext2Inode" | "FileHandle" | "NativeInode" | "native_inode"
                | "ext2_handle" | "ext2_adapter" | "ShrinkTicket" | "Held"
                | "read_dir_inode" | "ino32" | "read_inode" | "read_symlink_bytes"
                | "begin_resize_file_as" | "finish_shrink") {
                self.0.push(ident.to_string());
            }
        }
    }
    let root = std::env::var_os("BREENIX_HANDLES_SOURCE_ROOT").map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR"))).join("kernel/src");
    let mut problems = Vec::new();
    for file in ["ipc/fd.rs", "ipc/fifo.rs", "syscall/fs.rs", "syscall/metadata.rs",
        "fs/vfs/names.rs", "fs/vfs/mount.rs", "fs/namei.rs", "syscall/handlers.rs"] {
        let parsed = syn::parse_file(&fs::read_to_string(root.join(file)).unwrap()).unwrap();
        let mut b = Boundary::default();
        b.visit_file(&parsed);
        if !b.0.is_empty() { problems.push(format!("{file}: {}", b.0.join(", "))); }
    }
    assert!(problems.is_empty(), "descriptor backend boundary:\n{}", problems.join("\n"));
}

#[test]
fn boot_mounts_probe_by_magic() {
    use syn::visit::{self, Visit};
    #[derive(Default)]
    struct Boundary { backend: Vec<String>, calls: Vec<String> }
    impl<'ast> Visit<'ast> for Boundary {
        fn visit_ident(&mut self, ident: &'ast syn::Ident) {
            if matches!(ident.to_string().as_str(), "ext2" | "Ext2Fs" | "FileHandle"
                | "root_fs_read" | "read_inode" | "init_root_fs" | "init_home_fs"
                | "shutdown_filesystems" | "filesystem_states") {
                self.backend.push(ident.to_string());
            }
        }
        fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
            if let syn::Expr::Path(p) = &*call.func {
                self.calls.push(p.path.segments.last().unwrap().ident.to_string());
            }
            visit::visit_expr_call(self, call);
        }
    }
    let root = std::env::var_os("BREENIX_BOOT_SOURCE_ROOT").map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR"))).join("kernel/src");
    let mut problems = Vec::new();
    for file in ["main.rs", "main_aarch64.rs", "syscall/reboot.rs", "fs/procfs/mod.rs",
        "boot/target.rs", "gpu/mod.rs", "gpu/gk208/c2/runtime.rs"] {
        let source = fs::read_to_string(root.join(file)).unwrap();
        let parsed = syn::parse_file(&source).unwrap();
        let mut b = Boundary::default();
        b.visit_file(&parsed);
        if !b.backend.is_empty() { problems.push(format!("{file}: {:?}", b.backend)); }
        if file.starts_with("main") {
            for call in ["mount_root", "mount_home", "init_services"] {
                if !b.calls.iter().any(|c| c == call) { problems.push(format!("{file} missing {call}")); }
            }
            // E24 ledger 503: the root label follows the mounted backend.
            for line in ["{} root filesystem mounted", "kernel::fs::vfs::root_kind()",
                "ext2 home filesystem mounted at /home", "EXT2_MOUNT"] {
                assert!(source.contains(line), "{file} lost {line}");
            }
        }
        if file == "syscall/reboot.rs" && !b.calls.iter().any(|c| c == "shutdown") { problems.push("reboot must call vfs shutdown".into()); }
    }
    assert!(problems.is_empty(), "boot backend boundary:\n{}", problems.join("\n"));
    let declarations = fs::read_to_string(root.join("fs/mod.rs")).unwrap();
    let parsed = syn::parse_file(&declarations).unwrap();
    assert!(!parsed.items.iter().any(|i| matches!(i, syn::Item::Mod(m) if m.ident == "ext2")),
        "backends must be declared by filesystems!");
    let formats = parsed.items.iter().find_map(|item| match item {
        syn::Item::Macro(item) if item.mac.path.is_ident("filesystems") => Some(&item.mac.tokens),
        _ => None,
    }).expect("boot format registry");
    let formats = formats.to_string();
    let formats: Vec<_> = formats.split(',').map(str::trim).filter(|name| !name.is_empty()).collect();
    assert!(formats.contains(&"ext2") && formats.contains(&"breenfs"),
        "both disk formats must be discoverable by magic: {formats:?}");
    for file in ["fs/vfs/boot.rs", "fs/vfs/format.rs"] {
        let source = fs::read_to_string(root.join(file)).unwrap();
        let mut b = Boundary::default();
        b.visit_file(&syn::parse_file(&source).unwrap());
        assert!(b.backend.is_empty(), "{file} names {:?}", b.backend);
    }
    let format = fs::read_to_string(root.join("fs/vfs/format.rs")).unwrap();
    for field in ["kind", "probe", "mount"] { assert!(format.contains(&format!("pub {field}:"))); }
    assert!(format.contains("(format.probe)") && format.contains("(format.mount)"));
}
