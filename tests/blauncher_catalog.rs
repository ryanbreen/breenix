#[path = "../userspace/programs/src/blauncher/catalog.rs"]
mod catalog;

use catalog::{filter, parse, Mode};
use syn::visit::Visit;

fn uses_window_constructor(source: &str) -> bool {
    #[derive(Default)]
    struct Constructors(bool);
    impl<'ast> Visit<'ast> for Constructors {
        fn visit_expr_path(&mut self, expr: &'ast syn::ExprPath) {
            let mut segments = expr.path.segments.iter().rev();
            self.0 |= segments.next().is_some_and(|method| {
                (method.ident == "new" || method.ident == "new_without_fonts")
                    && segments.next().is_some_and(|ty| ty.ident == "Window")
            });
            syn::visit::visit_expr_path(self, expr);
        }
        /// The app runner opens the window for `run(title, size, &mut app)`.
        fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
            self.0 |= call.args.len() == 3
                && matches!(&*call.func, syn::Expr::Path(func) if func.path.is_ident("run"));
            syn::visit::visit_expr_call(self, call);
        }
        /// A demo's `main` gives back the runner's error; `demos/stage.rs` calls the runner.
        fn visit_path(&mut self, path: &'ast syn::Path) {
            let names: Vec<_> = path.segments.iter().map(|segment| segment.ident.to_string()).collect();
            self.0 |= names == ["breengel", "app", "AppError"];
            syn::visit::visit_path(self, path);
        }
    }
    let mut constructors = Constructors::default();
    constructors.visit_file(&syn::parse_file(source).unwrap());
    constructors.0
}

#[test]
fn parses_good_rows_and_reports_each_bad_line() {
    let text = "# apps\n\nTerminal\tA terminal\tgui\t/usr/bin/bterm\t--new\nshort\trow\n\tdescription\tgui\t/bin/thing\nName\tdescription\tother\t/bin/thing\nName\tdescription\tterminal\trelative\nShell\tCommand line\tterminal\t/bin/bsh\n";
    let (entries, errors) = parse(text);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].name, "Terminal");
    assert_eq!(entries[0].description, "A terminal");
    assert_eq!(entries[0].mode, Mode::Gui);
    assert_eq!(entries[0].argv, ["/usr/bin/bterm", "--new"]);
    assert_eq!(entries[1].mode, Mode::Terminal);
    assert_eq!(errors.iter().map(|e| (e.line, e.reason.as_str())).collect::<Vec<_>>(), [
        (4, "too few fields"), (5, "empty name"), (6, "unknown mode"), (7, "relative argv[0]"),
    ]);
}

#[test]
fn filters_name_or_description_in_catalog_order() {
    let (entries, errors) = parse("Alpha\tSystem LOG viewer\tgui\t/bin/a\nLogbook\tOther\tterminal\t/bin/b\nThird\tElse\tgui\t/bin/c\n");
    assert!(errors.is_empty());
    let names = |query| filter(&entries, query).iter().map(|e| e.name.as_str()).collect::<Vec<_>>();
    assert_eq!(names("lOg"), ["Alpha", "Logbook"]);
    assert_eq!(names(""), ["Alpha", "Logbook", "Third"]);
    assert!(names("missing").is_empty());
}

#[test]
fn shipped_catalog_parses_without_errors() {
    let text = std::fs::read_to_string("userspace/programs/share/applications/catalog").unwrap();
    let (entries, errors) = parse(&text);
    assert!(!entries.is_empty());
    let icon_kit = entries.iter().find(|entry| entry.name == "Breenix Icon Kit").expect("Breenix Icon Kit is installed in the launcher");
    assert_eq!(icon_kit.mode, Mode::Gui);
    assert_eq!(icon_kit.argv, ["/usr/bin/biconkit"]);
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn terminal_shortcuts_pass_separate_arguments() {
    let (entries, errors) = parse(include_str!("../userspace/programs/share/applications/catalog"));
    assert!(errors.is_empty(), "{errors:?}");
    let shortcut = |name: &str| {
        let entry = entries.iter().find(|entry| entry.name == name).unwrap();
        assert_eq!(entry.mode, Mode::Terminal);
        &entry.argv
    };
    assert_eq!(shortcut("URL Fetch").as_slice(), ["/usr/bin/curl", "--help"]);
}

#[test]
fn shipped_catalog_modes_match_installed_programs() {
    let text = std::fs::read_to_string("userspace/programs/share/applications/catalog").unwrap();
    let (entries, errors) = parse(&text);
    assert!(errors.is_empty(), "{errors:?}");
    let build = std::fs::read_to_string("userspace/programs/build.sh").unwrap();
    let binaries = build.split_once("STD_BINARIES=(\n").unwrap().1.split_once("\n)").unwrap().0;
    for entry in entries {
        let program = &entry.argv[0];
        if entry.mode != Mode::Gui && !program.starts_with("/usr/bin/") {
            continue;
        }
        let name = program.strip_prefix("/usr/bin/").expect("GUI program must be in /usr/bin");
        if entry.mode == Mode::Gui {
            let installed = binaries.lines().any(|line| line.trim() == format!("\"{name}\"")) || name == "guskit" && build.contains("build_guskit");
            assert!(installed, "{}: {program} is not installed by build.sh", entry.name);
        }
        let legacy = std::path::PathBuf::from(format!("userspace/programs/src/{name}.rs"));
        let package = std::path::PathBuf::from(format!("userland/{name}/src"));
        let sources = if legacy.is_file() {
            vec![legacy]
        } else if name == "guskit" {
            vec!["guskit/app/src/guskit.rs".into()]
        } else {
            // Userland entry points delegate to their package library.
            vec![package.join("main.rs"), package.join("lib.rs")]
        };
        let creates_window = sources.iter().any(|path| {
            let source = std::fs::read_to_string(path)
                .unwrap_or_else(|e| panic!("{}: source for {program}: {e}", entry.name));
            uses_window_constructor(&source)
        });
        assert_eq!(creates_window, entry.mode == Mode::Gui, "{}: {program} mode does not match its window creation", entry.name);
    }
}
