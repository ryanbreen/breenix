use quote::ToTokens;
use std::fs;

fn function(source: &str, name: &str) -> syn::ItemFn {
    let mut definitions = syn::parse_file(source).unwrap().items.into_iter().filter_map(|item| {
        match item {
            syn::Item::Fn(item) if item.sig.ident == name => Some(item),
            _ => None,
        }
    });
    let definition = definitions.next().unwrap_or_else(|| panic!("missing function {name}"));
    assert!(definitions.next().is_none(), "ambiguous function {name}");
    definition
}

fn compact(value: &impl ToTokens) -> String {
    value.to_token_stream().to_string().split_whitespace().collect()
}

#[test]
fn desktop_is_shared_and_does_not_start_gettys() {
    let source = fs::read_to_string("userspace/programs/src/init.rs").unwrap();
    let desktop = compact(&function(&source, "run_desktop_mode"));
    assert!(!desktop.contains("cfg(target_arch"));
    assert!(!desktop.contains("getty"));
    assert!(!desktop.contains("run_console_mode"));
    assert!(desktop.contains("run_boot_script()"));
    assert!(desktop.contains("Scope::Desktop"));
    // The desktop is bdm's login screen and sessions: init starts no client of its
    // own, whose window (root's) would show on the login screen.
    assert!(desktop.contains("supervisor.running(\"bdm\")"));
    assert!(!desktop.contains("spawn("));
    assert!(!desktop.contains("start_bounce"));
}
