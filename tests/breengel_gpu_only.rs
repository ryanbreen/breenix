//! gpu-raster owns §2.4 enforcement; gpu-apps/gpu-display migrate existing forbidden consumers.
use std::{collections::HashSet,fs,path::{Path,PathBuf}};
use syn::{visit::{self,Visit},Expr,ExprCall,ExprMethodCall,ItemFn,ImplItemFn,ItemImpl,UseTree};

/// Named exceptions to §2.4's two sanctioned upload sites: a file, the one function in it
/// that may make one upload call, and the ruling that bounds it. Ruling B36: the run stage,
/// drawn on the GPU, uploads only a failing case's expected and difference panes, tagged
/// Fixture (§2.4's failure artifacts), so a passing run makes no upload; `stage_upload_reach`
/// holds its one upload function to that path. B40 additionally permits reset recovery,
/// reached only by gpu_here after the existing context reports RESET.
const EXCEPTIONS: &[(&str, &str, &str)] = &[("libs/libbreenix/src/suite_stage.rs", "upload_fixture", "B36/B40")];
const SUITE_INTENT: &str = "libs/libbreenix/src/suite_intent.rs";

#[derive(Default)]
struct Uploads { bgl:bool, texture:bool, permitted:bool, exception:Option<&'static str>, excepted:bool, used:usize, probe_artifacts: bool, suite_intent: bool, callback_calls: Option<usize>, aliases:HashSet<String>, violations:Vec<String> }
impl Uploads {
    fn function(&mut self,name:&str,signature:&syn::Signature,body:&syn::Block){
        let (old,old_excepted)=(self.permitted,self.excepted);
        let typed=|wanted:&str|signature.inputs.iter().any(|arg|matches!(arg,syn::FnArg::Typed(t) if matches!(&*t.ty,syn::Type::Path(p) if p.path.segments.last().is_some_and(|s|s.ident==wanted))));
        self.permitted=self.bgl && ((self.texture && name=="from_decoded" && typed("Decoded")) || (name=="fixture_upload" && typed("DeclaredFixture")) || (name=="geometry_upload" && typed("CrossingTable")));
        self.excepted=self.exception==Some(name);
        // These two functions call the evidence publisher passed by suite::run.
        // Its only uses in each body must be direct, zero-argument calls.
        let callback = self.suite_intent && match name {
            "hold_page" => has_upload_callback(signature, "FnOnce"),
            "show" => has_upload_callback(signature, "FnMut"),
            _ => false,
        };
        let outer_calls = std::mem::replace(&mut self.callback_calls, callback.then_some(0));
        visit::visit_block(self,body);
        if let Some(calls) = std::mem::replace(&mut self.callback_calls, outer_calls) {
            use quote::ToTokens;
            if calls != upload_identifiers(body.to_token_stream()) {
                self.violations.push(format!("{name}: evidence callback must only be called directly"));
            }
        }
        self.permitted=old;self.excepted=old_excepted;
    }
    fn upload(&mut self,name:&str){
        if !matches!(name,"upload"|"upload_raw") || self.permitted {return;}
        if self.excepted && self.used==0 {self.used=1;return;}
        self.violations.push(format!("{name}: outside Texture::from_decoded(Decoded), fixture_upload(DeclaredFixture) or a listed exception"));

    }
}
fn has_upload_callback(signature: &syn::Signature, bound: &str) -> bool {
    signature.inputs.iter().any(|arg| matches!(arg, syn::FnArg::Typed(arg)
        if matches!(&*arg.pat, syn::Pat::Ident(id) if id.ident == "upload" && id.subpat.is_none())
        && matches!(&*arg.ty, syn::Type::ImplTrait(ty) if ty.bounds.len() == 1
            && matches!(&ty.bounds[0], syn::TypeParamBound::Trait(trait_bound)
                if trait_bound.path.segments.len() == 1 && trait_bound.path.segments[0].ident == bound
                && matches!(&trait_bound.path.segments[0].arguments,
                    syn::PathArguments::Parenthesized(args) if args.inputs.is_empty()
                    && matches!(args.output, syn::ReturnType::Default))))))
}

fn upload_identifiers(tokens: proc_macro2::TokenStream) -> usize {
    tokens.into_iter().map(|token| match token {
        proc_macro2::TokenTree::Ident(id) => usize::from(id == "upload"),
        proc_macro2::TokenTree::Group(group) => upload_identifiers(group.stream()),
        _ => 0,
    }).sum()
}

impl<'ast> Visit<'ast> for Uploads {
    fn visit_item_impl(&mut self,item:&'ast ItemImpl){
        let old=self.texture;self.texture=matches!(&*item.self_ty,syn::Type::Path(p) if p.path.segments.last().is_some_and(|s|s.ident=="Texture"));
        visit::visit_item_impl(self,item);self.texture=old;
    }
    fn visit_item_fn(&mut self,f:&'ast ItemFn){self.function(&f.sig.ident.to_string(),&f.sig,&f.block);}
    fn visit_impl_item_fn(&mut self,f:&'ast ImplItemFn){self.function(&f.sig.ident.to_string(),&f.sig,&f.block);}
    fn visit_expr_call(&mut self,e:&'ast ExprCall){
        if let Expr::Path(p)=&*e.func {if let Some(last)=p.path.segments.last(){
            if p.path.segments.iter().any(|s| s.ident == "DeclaredFixture") && e.args.iter().any(|arg| {
                struct Leaks(bool);
                impl<'ast> Visit<'ast> for Leaks {
                    fn visit_expr_method_call(&mut self, e: &'ast ExprMethodCall) {
                        self.0 |= e.method == "leak";
                        visit::visit_expr_method_call(self, e);
                    }
                    fn visit_expr_call(&mut self, e: &'ast ExprCall) {
                        self.0 |= matches!(&*e.func, Expr::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == "leak"));
                        visit::visit_expr_call(self, e);
                    }
                }
                let mut leaks = Leaks(false); leaks.visit_expr(arg); leaks.0
            }) { self.violations.push("leaked CPU data declared as a fixture".into()); }
            let name=last.ident.to_string();
            let artifact_transfer = self.probe_artifacts && p.qself.is_none() && p.path.segments.len() == 2
                && p.path.segments[0].ident == "gt710_artifacts" && name == "upload";
            if let Some(calls) = self.callback_calls.as_mut().filter(|_| name == "upload"
                && p.qself.is_none() && p.path.is_ident("upload") && e.args.is_empty()) {
                *calls += 1;
            } else if !artifact_transfer {
                if self.aliases.contains(&name){self.upload("upload");}else{self.upload(&name);}
            }
            if name.starts_with("syscall") && !self.bgl && e.args.iter().any(|a|match a {
                Expr::Lit(l)=>matches!(&l.lit,syn::Lit::Int(n) if n.base10_parse::<u64>().is_ok_and(|v|v==416)),
                Expr::Path(p)=>p.path.segments.last().is_some_and(|s|s.ident=="SYS_GPU"),_=>false,
            }) {self.violations.push("direct syscall 416 outside BGL".into());}
        }}visit::visit_expr_call(self,e);
    }
    fn visit_expr_method_call(&mut self,e:&'ast ExprMethodCall){self.upload(&e.method.to_string());visit::visit_expr_method_call(self,e);}
}
fn refuse(source:&str,bgl:bool)->Vec<String>{refuse_except(source,bgl,None)}
fn refuse_except(source:&str,bgl:bool,exception:Option<&'static str>)->Vec<String>{
    upload_violations(source, bgl, exception, false, false)
}
fn upload_violations(source:&str,bgl:bool,exception:Option<&'static str>,probe_artifacts:bool,suite_intent:bool)->Vec<String>{
    fn aliases(tree:&UseTree,out:&mut HashSet<String>){match tree{
        UseTree::Path(p)=>aliases(&p.tree,out),UseTree::Group(g)=>for t in &g.items{aliases(t,out)},
        UseTree::Rename(r) if matches!(r.ident.to_string().as_str(),"upload"|"upload_raw")=>{out.insert(r.rename.to_string());},_=>{}
    }}
    let ast=syn::parse_file(source).expect("owned Rust source must parse");let mut v=Uploads{bgl,exception,probe_artifacts,suite_intent,..Uploads::default()};
    struct Imports<'a>(&'a mut HashSet<String>);impl<'ast> Visit<'ast> for Imports<'_>{fn visit_item_use(&mut self,u:&'ast syn::ItemUse){aliases(&u.tree,self.0);}}
    Imports(&mut v.aliases).visit_file(&ast);v.visit_file(&ast);v.violations
}
fn files(path:&Path,out:&mut Vec<PathBuf>){
    let mut entries:Vec<_>=fs::read_dir(path).unwrap().map(|e|e.unwrap().path()).collect();entries.sort();
    for p in entries {if p.is_dir(){files(&p,out);}else if p.extension().is_some_and(|s|s=="rs"){out.push(p);}}
}
#[test]
fn planted_raw_pixel_library_and_renamed_upload_are_refused(){
    let planted=include_str!("fixtures/breengel-cpu-render/src/lib.rs");
    assert!(!refuse("fn f() { DeclaredFixture::table(rendered.leak()); }", false).is_empty());
    assert!(!refuse(planted,false).is_empty(),"gpu-raster: planted raw mutable-pixel uploader escaped");
    assert!(!refuse("use bgl::upload as concealed; fn f(x: &mut [u8]) {concealed(x);}",false).is_empty());
    assert!(!refuse("fn f() {raw::syscall3(416,0,0,0);}",false).is_empty());
    assert!(refuse("impl Texture {fn from_decoded(image: libimg::Decoded) {gpu::upload(image);}}",true).is_empty());
    assert!(!refuse("fn from_decoded(raw: &mut [u8]) {gpu::upload(raw);}",true).is_empty());
    // A listed exception admits one upload, in its own function only.
    assert!(refuse_except("impl Gpu {fn show(&mut self) {gpu::upload(f);}}",false,Some("show")).is_empty());
    assert!(!refuse_except("impl Gpu {fn show(&mut self) {gpu::upload(f);gpu::upload(g);}}",false,Some("show")).is_empty());
    assert!(!refuse_except("fn present() {gpu::upload(f);}",false,Some("show")).is_empty());
    let report = "fn present() { gt710_artifacts::upload(); gpu::upload(f); }";
    assert_eq!(upload_violations(report, false, None, true, false).len(), 1);
    assert_eq!(upload_violations(report, false, None, false, false).len(), 2);
}

#[test]
fn intent_callback_keeps_real_uploads_forbidden() {
    let scan = |source| upload_violations(source, false, None, false, true);
    assert!(scan("fn show(mut upload: impl FnMut()) { upload(); }").is_empty());
    assert!(!scan("fn show(mut upload: impl FnMut()) { upload(); gpu::upload(pixels); }").is_empty());
    assert!(!scan("fn show(mut upload: impl FnMut()) { let upload = gpu::upload; upload(); }").is_empty());
}
/// The stage's upload function is reached only as a failing case's failure artifacts:
/// `upload_fixture` is called only by `artifacts`, and `artifacts` only by `record`, inside a
/// condition on a failing `Outcome`, or by restore on the B40 reset-recovery path.
/// Returns each call that breaks those call boundaries, by caller.
fn stage_upload_reach(source: &str) -> Vec<String> {
    use quote::ToTokens;
    #[derive(Default)]
    struct Calls { function: Vec<String>, failing: usize, resetting: usize, violations: Vec<String> }
    impl Calls {
        fn called(&mut self, name: &str) {
            let caller = self.function.last().map_or("", String::as_str);
            let allowed = match name {
                "upload_fixture" => matches!(caller, "artifacts" | "restore_pictures"),
                "restore_pictures" => caller == "gpu_here",
                "artifacts" => caller == "record" && self.failing > 0,
                "ResetRecovery" => caller == "confirmed" && self.resetting > 0,
                _ => true,
            };
            if !allowed { self.violations.push(format!("{caller} calls {name}")); }
        }
    }
    impl<'ast> Visit<'ast> for Calls {
        fn visit_item_fn(&mut self, f: &'ast ItemFn) {
            self.function.push(f.sig.ident.to_string()); visit::visit_item_fn(self, f); self.function.pop();
        }
        fn visit_impl_item_fn(&mut self, f: &'ast ImplItemFn) {
            self.function.push(f.sig.ident.to_string()); visit::visit_impl_item_fn(self, f); self.function.pop();
        }
        fn visit_expr_if(&mut self, e: &'ast syn::ExprIf) {
            self.visit_expr(&e.cond);
            let failing = e.cond.to_token_stream().to_string().contains("Outcome :: Fail");
            let resetting = e.cond.to_token_stream().to_string() == "status == 0 && counters . state == gpu :: abi :: context_state :: RESET";
            self.failing += failing as usize;
            self.resetting += resetting as usize;
            self.visit_block(&e.then_branch);
            self.resetting -= resetting as usize;
            self.failing -= failing as usize;
            if let Some((_, other)) = &e.else_branch { self.visit_expr(other); }
        }
        fn visit_expr_method_call(&mut self, e: &'ast ExprMethodCall) {
            self.called(&e.method.to_string()); visit::visit_expr_method_call(self, e);
        }
        fn visit_expr_call(&mut self, e: &'ast ExprCall) {
            match &*e.func {
                Expr::Path(p) => {
                    if let Some(last) = p.path.segments.last() { self.called(&last.ident.to_string()); }
                    for arg in &e.args { self.visit_expr(arg); }
                }
                _ => visit::visit_expr_call(self, e),
            }
        }
        fn visit_expr_path(&mut self, e: &'ast syn::ExprPath) {
            // A method named as a value (`Gpu::artifacts`) could be called anywhere.
            if let Some(last) = e.path.segments.last().filter(|_| e.path.segments.len() > 1) {
                if matches!(last.ident.to_string().as_str(), "upload_fixture" | "artifacts" | "restore_pictures" | "ResetRecovery") { self.violations.push(format!("{} is used as a value", last.ident)); }
            }
            visit::visit_expr_path(self, e);
        }
    }
    let mut calls = Calls::default();
    calls.visit_file(&syn::parse_file(source).expect("owned Rust source must parse"));
    calls.violations
}

#[test]
fn stage_uploads_only_failure_artifacts() {
    // Planted: a forked case restoring pictures by upload, and artifacts outside a failing outcome.
    assert!(!stage_upload_reach("fn sample() { g.restore_pictures(k, ResetRecovery); }").is_empty());
    assert!(!stage_upload_reach("fn sample() { let f = Gpu::restore_pictures; }").is_empty());
    assert!(stage_upload_reach("impl Gpu { fn restore_pictures(&mut self) { self.upload_fixture(1, 1, &p); } }").is_empty());
    assert!(!stage_upload_reach("fn record() { g.artifacts(f); }").is_empty());
    assert!(!stage_upload_reach("fn record() { if matches!(outcome, Outcome::Fail { .. }) {} else { g.artifacts(f); } }").is_empty());
    assert!(!stage_upload_reach("fn record() { let f = Gpu::upload_fixture; }").is_empty());
    assert!(!stage_upload_reach("fn sample() { Gpu::upload_fixture(g, 1, 1, &p); }").is_empty());
    assert!(stage_upload_reach("impl Gpu { fn artifacts(&mut self) { self.upload_fixture(1, 1, &p); } }
        fn record() { if let Some(f) = last.filter(|f| matches!(outcome, Outcome::Fail { .. })) { g.artifacts(f); } }").is_empty());
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let stage = fs::read_to_string(root.join("libs/libbreenix/src/suite_stage.rs")).unwrap();
    // Removing RESET authorization must fail the same guard that judges production.
    let unguarded = stage.replace("status == 0 && counters.state == gpu::abi::context_state::RESET", "true");
    assert_ne!(stage, unguarded, "RESET authorization predicate missing");
    assert!(!stage_upload_reach(&unguarded).is_empty(), "recovery without RESET escaped");
    assert!(!stage_upload_reach("fn confirmed() { ResetRecovery(()) }").is_empty());
    assert!(stage_upload_reach("fn confirmed() { if status == 0 && counters.state == gpu::abi::context_state::RESET { Some(ResetRecovery(())) } else { None } }").is_empty());
    let mut paths = vec![root.join("libs/libbreenix/src/suite_stage.rs")];
    files(&root.join("libs/libbreenix/src/suite_stage"), &mut paths);
    for path in paths {
        let found = stage_upload_reach(&fs::read_to_string(&path).unwrap());
        assert!(found.is_empty(), "{}: the stage's upload is reached other than as a failing case's artifacts: {}", path.display(), found.join(", "));
    }
}

/// Production reference dependencies and their local crate names. Installed programs
/// share a manifest with the suites, so their source inspection uses these names too.
fn reference_names(manifest: &str) -> Vec<String> { package_names(manifest, "libgfx-ref") }
/// The local crate names under which a manifest's production dependencies name `wanted`.
fn package_names(manifest: &str, wanted: &str) -> Vec<String> {
    let doc: toml::Value = manifest.parse().expect("valid Cargo manifest");
    fn collect(doc: &toml::Value, wanted: &str, out: &mut Vec<String>) {
        for kind in ["dependencies", "build-dependencies"] {
            if let Some(deps) = doc.get(kind).and_then(toml::Value::as_table) {
                for (key, value) in deps {
                    let package = value.get("package").and_then(toml::Value::as_str).unwrap_or(key);
                    if package.replace('_', "-") == wanted { out.push(key.replace('-', "_")); }
                }
            }
        }
    }
    let mut out = Vec::new();
    collect(&doc, wanted, &mut out);
    if let Some(targets) = doc.get("target").and_then(toml::Value::as_table) {
        for target in targets.values() { collect(target, wanted, &mut out); }
    }
    out
}
fn reference_dependencies(manifest: &str) -> Vec<String> { reference_names(manifest) }
fn reference_uses(source: &str, names: &[String]) -> bool {
    struct Paths<'a> { names: &'a [String], found: bool }
    impl<'ast> Visit<'ast> for Paths<'_> {
        fn visit_ident(&mut self, ident: &'ast syn::Ident) {
            if self.names.iter().any(|name| ident == name) { self.found = true; }
        }
    }
    let mut paths = Paths { names, found: false };
    paths.visit_file(&syn::parse_file(source).expect("owned Rust source must parse"));
    paths.found
}
#[test]
fn renamed_or_dotted_reference_dependencies_are_refused(){
    assert!(!reference_dependencies("[dependencies]\nlibgfx-ref = { path = \"../libgfx-ref\" }\n").is_empty());
    assert!(!reference_dependencies("[dependencies]\ncpu = { package = \"libgfx-ref\", path = \"../libgfx-ref\" }\n").is_empty());
    assert!(!reference_dependencies("[dependencies.cpu]\npackage = \"libgfx-ref\"\npath = \"../libgfx-ref\"\n").is_empty());
    assert!(!reference_dependencies("[dependencies.libgfx_ref]\npath = \"../libgfx-ref\"\n").is_empty());
    assert!(!reference_dependencies("[target.'cfg(target_os = \"none\")'.build-dependencies]\nlibgfx-ref = \"*\"\n").is_empty());
    assert!(reference_dependencies("[dev-dependencies]\nlibgfx-ref = { path = \"../libgfx-ref\" }\n").is_empty());
    assert!(reference_dependencies("[dependencies]\nlibgfx = { path = \"../libgfx\" }\n").is_empty());
}
#[test]
fn production_dependencies_and_upload_sites_are_gpu_only(){
    let root=Path::new(env!("CARGO_MANIFEST_DIR"));let mut bad=Vec::new();
    let installed = fs::read_to_string(root.join("userspace/programs/Cargo.toml")).unwrap();
    let installed_names = reference_names(&installed);
    // The shared suite dependency is permitted only in suite source; aliases are resolved
    // from the manifest before checking each installed program.
    for krate in ["kernel","libs/breengel","libs/libbui","libs/libicon","libs/libfont","libs/bgl","libs/libgfx","libs/libbreenix"] {
        let manifest=fs::read_to_string(root.join(krate).join("Cargo.toml")).unwrap();
        for line in reference_dependencies(&manifest) {bad.push(format!("{krate}: production dependency on libgfx-ref: {line}"));}
    }
    for krate in ["libs/breengel","libs/libbui","libs/libicon","libs/libfont","libs/bgl","libs/libgfx","userspace/programs"] {
        let mut paths=Vec::new();files(&root.join(krate).join("src"),&mut paths);
        for path in paths {
            let relative=path.strip_prefix(root).unwrap().to_string_lossy();
            if relative.contains("/suite_") {continue;}
            let source=fs::read_to_string(&path).unwrap();
            if source.contains("from_judged_record") {
                bad.push(format!("{relative}: suite-only judged picture decoder"));
            }
            // Only suite binaries' expectation code may name the CPU reference.
            if source.contains("libgfx_ref") || (krate == "userspace/programs" && reference_uses(&source, &installed_names)) {bad.push(format!("{relative}: uses libgfx_ref outside a suite"));}
            // The core's own device implementation and libbreenix's syscall wrapper are not API consumers.
            if relative.contains("_test") || relative.ends_with("/gpu_exec_probe.rs") || relative.ends_with("/gpu_fault_acceptance.rs"){continue;}
            // probe emits C1 and display evidence through the HTTP artifact producer.
            let probe_artifacts = relative == "userspace/programs/src/probe.rs";
            for reason in upload_violations(&source,krate=="libs/bgl",None,probe_artifacts,false) {bad.push(format!("{relative}: {reason}"));}
        }
    }
    // libbreenix's suite runner, its stage included, calls BGL's upload only at a listed
    // exception; gpu.rs and its gpu/ module are the system call wrapper that defines upload
    // and audits it.
    let mut paths=Vec::new();files(&root.join("libs/libbreenix/src"),&mut paths);
    for path in paths {
        let relative=path.strip_prefix(root).unwrap().to_string_lossy().into_owned();
        if relative=="libs/libbreenix/src/gpu.rs" || relative.starts_with("libs/libbreenix/src/gpu/") {continue;}
        let exception=EXCEPTIONS.iter().find(|(file,_,_)|*file==relative).map(|(_,function,_)|*function);
        let source = fs::read_to_string(&path).unwrap();
        if relative != SUITE_INTENT && source.contains("from_judged_record") {
            bad.push(format!("{relative}: suite-only judged picture decoder"));
        }
        for reason in upload_violations(&source,false,exception,false,relative==SUITE_INTENT) {bad.push(format!("{relative}: {reason}"));}
    }
    assert!(bad.is_empty(),"gpu-raster enforcement; gpu-apps/gpu-display consumers still require migration:\n{}",bad.join("\n"));
}

#[test]
fn installed_program_cannot_hide_reference_behind_a_package_alias() {
    let manifest = "[dependencies]\ncpu = { package = \"libgfx-ref\", path = \"../libgfx-ref\" }\n";
    let names = reference_names(manifest);
    assert!(reference_uses("fn main() { cpu::shapes::fill_rect(); }", &names));
    assert!(reference_uses("use cpu as raster; fn main() { raster::shapes::fill_rect(); }", &names));
    assert!(!reference_uses("fn main() { libgfx::shapes::fill_rect(); }", &names));
}

#[test]
fn crossing_geometry_upload_is_narrowly_typed_and_bgl_owned() {
    assert!(refuse("fn geometry_upload(table: libfont::crossings::CrossingTable) { gpu::upload(table.bytes()); }", true).is_empty());
    assert!(!refuse("fn geometry_upload(table: libfont::crossings::CrossingTable) { gpu::upload(table.bytes()); }", false).is_empty());
    assert!(!refuse("fn geometry_upload(pixels: &[u8]) { gpu::upload(pixels); }", true).is_empty());
    assert!(!refuse("fn other(table: libfont::crossings::CrossingTable) { gpu::upload(table.bytes()); }", true).is_empty());
}

#[test]
fn cpu_glyph_rasterization_is_reference_only() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    assert!(!root.join("libs/libfont/src/rasterizer.rs").exists(), "gpu-text: CPU rasterizer remains in libfont");
    let font = fs::read_to_string(root.join("libs/libfont/src/lib.rs")).unwrap();
    assert!(!font.contains("fn rasterize_glyph"), "gpu-text: CPU font raster entry point remains");
    let watcher = fs::read_to_string(root.join("libs/breengel/src/font.rs")).unwrap();
    assert!(watcher.contains("libgfx::ttf_font::{CachedFont, Font}"), "gpu-text: FontWatcher needs the GPU cache");
}

fn encoder_reachable(manifest: &Path, suite_artifacts: bool, visited: &mut HashSet<(PathBuf, bool)>) -> bool {
    let manifest = manifest.canonicalize().expect("local crate manifest");
    if !visited.insert((manifest.clone(), suite_artifacts)) { return false; }
    let text = fs::read_to_string(&manifest).unwrap();
    let doc: toml::Value = text.parse().unwrap();
    if doc["package"]["name"].as_str() == Some("libimg-encode") { return true; }
    // The only optional encoder edge allowed in this graph is libuitest's
    // suite feature. Treat an unexpected default or a second feature path
    // to that edge as reachable.
    let suite_only = !suite_artifacts
        && doc["package"]["name"].as_str() == Some("libuitest")
        && doc.get("features").and_then(toml::Value::as_table).is_some_and(|features| {
            features.len() == 1
                && matches!(features.get("suite-artifacts").and_then(toml::Value::as_array),
                    Some(items) if items.len() == 1 && items[0].as_str() == Some("dep:libimg-encode"))
        });
    fn dependencies(doc: &toml::Value, base: &Path, suite_only: bool, visited: &mut HashSet<(PathBuf, bool)>) -> bool {
        for kind in ["dependencies", "build-dependencies"] {
            if let Some(deps) = doc.get(kind).and_then(toml::Value::as_table) {
                for (name, dep) in deps {
                    if suite_only && kind == "dependencies" && name == "libimg-encode"
                        && dep.get("optional").and_then(toml::Value::as_bool) == Some(true)
                    {
                        continue;
                    }
                    if let Some(path) = dep.get("path").and_then(toml::Value::as_str) {
                        if encoder_reachable(&base.join(path).join("Cargo.toml"), selects_suite_artifacts(dep), visited) { return true; }
                    }
                }
            }
        }
        false
    }
    let base = manifest.parent().unwrap();
    dependencies(&doc, base, suite_only, visited) || doc.get("target").and_then(toml::Value::as_table)
        .is_some_and(|targets| targets.values().any(|target| dependencies(target, base, false, visited)))
}
fn selects_suite_artifacts(dependency: &toml::Value) -> bool {
    dependency.get("features").and_then(toml::Value::as_array)
        .is_some_and(|features| features.iter().any(|item| item.as_str() == Some("suite-artifacts")))
}
/// The path dependencies of a manifest other than those naming `except`, by manifest path.
fn path_dependencies_except(manifest: &Path, except: &str) -> Vec<(PathBuf, bool)> {
    let doc: toml::Value = fs::read_to_string(manifest).unwrap().parse().unwrap();
    let base = manifest.parent().unwrap();
    let mut out = Vec::new();
    let mut collect = |doc: &toml::Value, top_level| for kind in ["dependencies", "build-dependencies"] {
        for (key, dep) in doc.get(kind).and_then(toml::Value::as_table).into_iter().flatten() {
            let package = dep.get("package").and_then(toml::Value::as_str).unwrap_or(key);
            if package.replace('_', "-") == except {
                assert!(top_level && kind == "dependencies" && key == except
                    && dep.get("path").and_then(toml::Value::as_str) == Some("../../libs/libimg-encode"),
                    "unexpected direct PNG encoder dependency: {kind}.{key}");
                continue;
            }
            if let Some(path) = dep.get("path").and_then(toml::Value::as_str) {
                out.push((base.join(path).join("Cargo.toml"), selects_suite_artifacts(dep)));
            }
        }
    };
    collect(&doc, true);
    for target in doc.get("target").and_then(toml::Value::as_table).into_iter().flat_map(|t| t.values()) { collect(target, false); }
    out
}

// DEV-116(3) and DEV-117(1) permit one direct encoder call behind the save module.
const GUSKIT_SAVE: &str = "userspace/programs/src/guskit/files.rs";
const GUSKIT_FILE_IO: &str = "userspace/programs/src/guskit/file_io.rs";

fn check_encoder_source(relative: &str, source: &str, names: &[String]) {
    use proc_macro2::{TokenStream, TokenTree};
    use quote::ToTokens;

    fn count_names(tokens: TokenStream, names: &[String]) -> usize {
        tokens.into_iter().map(|token| match token {
            TokenTree::Ident(id) => usize::from(id == "libimg_encode" || names.iter().any(|name| id == name)),
            TokenTree::Group(group) => count_names(group.stream(), names),
            _ => 0,
        }).sum()
    }

    struct DirectCalls(usize);
    impl<'ast> Visit<'ast> for DirectCalls {
        fn visit_expr_call(&mut self, call: &'ast ExprCall) {
            if let Expr::Path(path) = &*call.func {
                if path.qself.is_none() && path.path.segments.len() == 2
                    && path.path.segments[0].ident == "libimg_encode"
                    && path.path.segments[1].ident == "encode"
                {
                    self.0 += 1;
                }
            }
            visit::visit_expr_call(self, call);
        }
        // Local items do not form part of the file-save function's call site.
        fn visit_item(&mut self, _: &'ast syn::Item) {}
    }

    let file = syn::parse_file(source).expect("owned Rust source must parse");
    let total = count_names(file.to_token_stream(), names);
    if relative == GUSKIT_SAVE {
        let mut calls = DirectCalls(0);
        let save = file.items.iter().find_map(|item| match item {
            syn::Item::Fn(function) if function.sig.ident == "encode" => Some(function),
            _ => None,
        }).expect("Gus Kit file-save encoder");
        assert!(matches!(&save.vis, syn::Visibility::Restricted(vis)
            if vis.path.is_ident("super")), "{relative}: only the save module may call encode");
        calls.visit_block(&save.block);
        assert_eq!(calls.0, 1, "{relative}: file save must call libimg-encode directly once");
        assert_eq!(total, 1, "{relative}: PNG encoder reach outside Gus Kit's file-save call");
    } else {
        assert_eq!(total, 0, "{relative}: PNG encoder reach outside a suite or the Gus Kit save route");
    }
    let imports_save_helper = |attr: &syn::Attribute| {
        matches!(&attr.meta, syn::Meta::NameValue(value) if value.path.is_ident("path")
            && matches!(&value.value, Expr::Lit(lit) if matches!(&lit.lit, syn::Lit::Str(path)
                if path.value().ends_with("guskit/files.rs")
                    || (relative.starts_with("userspace/programs/src/guskit/") && path.value() == "files.rs"))))
    };
    let mut save_modules = 0;
    for item in &file.items {
        if let syn::Item::Mod(module) = item {
            if module.attrs.iter().any(imports_save_helper) {
                assert!(relative == GUSKIT_FILE_IO && module.ident == "files"
                    && matches!(module.vis, syn::Visibility::Inherited),
                    "{relative}: Gus Kit's encoder must live in the private file_io::files module");
                save_modules += 1;
            }
        }
    }
    if relative == GUSKIT_FILE_IO {
        assert_eq!(save_modules, 1, "{relative}: missing private save helper");
    }
}

#[test]
fn png_encoder_is_unreachable_from_upload_capable_crates() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let decoder = fs::read_to_string(root.join("libs/libimg/src/png/mod.rs")).unwrap();
    assert!(!decoder.contains("fn encode("), "gpu-text: encoder remains in the upload decoder crate");
    for krate in ["kernel", "libs/bgl", "libs/libgfx", "libs/libbui", "libs/libicon", "libs/breengel", "libs/libbreenix"] {
        assert!(!encoder_reachable(&root.join(krate).join("Cargo.toml"), false, &mut HashSet::new()),
            "{krate}: PNG encoder reachable through production dependencies");
    }
    // Ruling B26: the suites share userspace/programs' manifest with the installed programs, so
    // its direct encoder dependency serves suite expectations and the DEV-116(3) save route.
    let programs = root.join("userspace/programs/Cargo.toml");
    for (dependency, suite_artifacts) in path_dependencies_except(&programs, "libimg-encode") {
        assert!(!encoder_reachable(&dependency, suite_artifacts, &mut HashSet::new()),
            "userspace/programs: PNG encoder reachable through {}", dependency.display());
    }
    let ui = root.join("libs/libuitest/Cargo.toml");
    assert!(!encoder_reachable(&ui, false, &mut HashSet::new()), "libuitest enables the encoder outside suite-artifacts");
    assert!(encoder_reachable(&ui, true, &mut HashSet::new()), "suite artifact producers require the PNG encoder");
    let doc: toml::Value = fs::read_to_string(&programs).unwrap().parse().unwrap();
    let features = doc["features"].as_table().unwrap();
    let enabling: Vec<_> = features.iter().filter(|(_, values)| values.as_array().is_some_and(|values|
        values.iter().any(|name| name.as_str().is_some_and(|name| name == "ui-suite-artifacts" || name.ends_with("/suite-artifacts")))))
        .map(|(name, _)| name.as_str()).collect();
    assert_eq!(enabling, ["ui-suite-artifacts"]);
    let names = package_names(&fs::read_to_string(&programs).unwrap(), "libimg-encode");
    let mut paths = Vec::new(); files(&root.join("userspace/programs/src"), &mut paths);
    for path in paths {
        let relative = path.strip_prefix(root).unwrap().to_string_lossy().into_owned();
        if relative.contains("/suite_") { continue; }
        let source = fs::read_to_string(&path).unwrap();
        check_encoder_source(&relative, &source, &names);
    }
}

#[test]
fn installed_program_cannot_hide_the_encoder_behind_a_package_alias() {
    let names = package_names("[dependencies]\nenc = { package = \"libimg-encode\", path = \"../e\" }\n", "libimg-encode");
    assert!(reference_uses("fn main() { enc::encode(&i); }", &names));
    assert!(reference_uses("use enc as quiet; fn main() { quiet::encode(&i); }", &names));
    assert!(!reference_uses("fn main() { libimg::png::decode(&b); }", &names));
}

/// The libraries that EXCEPTIONS.md lets any program link, and Gus Kit with the other
/// programs, are Breenix's and Wonderland's own code to the last package.
#[test]
fn linked_libraries_and_programs_have_no_package_from_a_registry() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let exceptions = fs::read_to_string(root.join("EXCEPTIONS.md")).unwrap();
    let mut parts: Vec<_> = exceptions.lines().filter(|line| line.starts_with('|')).flat_map(|line| line.split('`'))
        .filter(|part| root.join(part).join("Cargo.toml").is_file()).collect();
    assert!(parts.contains(&"libs/libjson") && parts.contains(&"libs/console-font"), "{parts:?}");
    parts.push("userspace/programs");
    let mut bad = Vec::new();
    for part in parts {
        let doc: toml::Value = fs::read_to_string(root.join(part).join("Cargo.toml")).unwrap().parse().unwrap();
        let targets = doc.get("target").and_then(toml::Value::as_table).into_iter().flat_map(|t| t.values());
        for table in targets.chain([&doc]) {
            for kind in ["dependencies", "dev-dependencies", "build-dependencies"] {
                for (name, dependency) in table.get(kind).and_then(toml::Value::as_table).into_iter().flatten() {
                    if dependency.get("path").is_none() { bad.push(format!("{part}: {name}")); }
                }
            }
        }
    }
    // The lock file has what those bring in, too. Only a package from elsewhere has a source.
    let lock: toml::Value = fs::read_to_string(root.join("userspace/programs/Cargo.lock")).unwrap().parse().unwrap();
    let outside = lock["package"].as_array().unwrap().iter().filter(|package| package.get("source").is_some());
    bad.extend(outside.map(|package| format!("userspace/programs/Cargo.lock: {}", package["name"])));
    assert!(bad.is_empty(), "packages from outside:\n{}", bad.join("\n"));
}
