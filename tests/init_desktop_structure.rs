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

#[test]
fn supervised_bwm_forwards_measured_check_costs() {
    let source = fs::read_to_string("userspace/programs/src/init_services.rs").unwrap();
    let forwarding = compact(&function(&source, "desktop_log_receipt"));
    let receipt: syn::Expr = syn::parse_quote!(line.starts_with(b"VALUE bwm-check-us "));
    assert!(forwarding.contains(&compact(&receipt)));
}

#[test]
fn supervised_bwm_forwards_its_startup_banner() {
    let source = fs::read_to_string("userspace/programs/src/init_services.rs").unwrap();
    let forwarding = compact(&function(&source, "desktop_log_receipt"));
    let receipt: syn::Expr = syn::parse_quote!(line.starts_with(b"[bwm] Breenix Window Manager starting"));
    assert!(forwarding.contains(&compact(&receipt)));
}

#[test]
fn supervised_desktop_errors_are_not_hidden_by_stdout_filtering() {
    let source = fs::read_to_string("userspace/programs/src/init_services.rs").unwrap();
    let forwarding = compact(&function(&source, "desktop_log_receipt"));
    for prefix in ["[bwm] ERROR:", "[bwm] GPU frame failed:", "[bwm] Discovered window",
        "[bwm] compositor acknowledgment failed:", "[bwm] display held by another process:"] {
        let bytes = syn::LitByteStr::new(prefix.as_bytes(), proc_macro2::Span::call_site());
        let receipt: syn::Expr = syn::parse_quote!(line.starts_with(#bytes));
        assert!(forwarding.contains(&compact(&receipt)), "missing {prefix}");
    }
    assert!(source.contains("const DESKTOP: &str = \"bdm\";"));
    assert!(source.contains("let desktop = entry.def.name == DESKTOP && desktop_log_receipt(line);"));
    assert!(source.contains("if output.stream == \"stdout\" && readiness"));
    assert!(source.contains("else if (output.stream == \"stdout\" && oracle) || desktop"));
}
