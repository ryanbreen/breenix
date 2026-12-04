//! A fatal x86 kernel fault's ERROR report reaches the screen even while a login
//! session holds the console (ruling DEV-235). The console keeps WARN and ERROR
//! records off a held console until `console::panic_began()`; each kernel-fatal
//! exception report below must call it immediately before its first report,
//! because the invalid-opcode path halts without reaching the panic handler and the
//! others report their detail before it.
use std::fs;
use std::path::Path;

/// (handler, the text of its first report on the kernel-fatal path)
const FATAL_REPORTS: &[(&str, &str)] = &[
    ("double_fault_handler", "\"==================== DOUBLE FAULT ====================\""),
    ("divide_by_zero_handler", "\"EXCEPTION: DIVIDE BY ZERO\\n{:#?}\""),
    ("invalid_opcode_handler", "\"EXCEPTION: INVALID OPCODE at {:#x}\\n{:#?}\""),
    ("stack_segment_fault_handler", "\"EXCEPTION: STACK SEGMENT FAULT (#SS)\""),
    ("page_fault_handler", "\"STACK OVERFLOW DETECTED!\""),
    ("page_fault_handler", "\"EXCEPTION: PAGE FAULT\""),
];

fn handler_body<'a>(source: &'a str, name: &str) -> &'a str {
    let start = source
        .find(&format!("extern \"x86-interrupt\" fn {name}("))
        .unwrap_or_else(|| panic!("{name} missing"));
    let rest = &source[start + 1..];
    let end = rest.find("\nextern \"x86-interrupt\" fn ").map_or(rest.len(), |at| at + 1);
    &source[start..start + end]
}

#[test]
fn each_kernel_fatal_fault_marks_the_console_before_its_first_report() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = fs::read_to_string(root.join("kernel/src/interrupts.rs")).expect("interrupts.rs");
    for (handler, report) in FATAL_REPORTS {
        let body = handler_body(&source, handler);
        let at = body.find(report).unwrap_or_else(|| panic!("{handler}: report {report} missing"));
        let call = ["log::error!(", "crate::serial_println!("]
            .iter()
            .filter_map(|macro_call| body[..at].rfind(macro_call))
            .max()
            .unwrap_or_else(|| panic!("{handler}: no report call holds {report}"));
        let before = body[..call].trim_end();
        assert!(
            before.ends_with("crate::console::panic_began();"),
            "{handler}: the statement before the report {report} is not crate::console::panic_began();"
        );
    }
}
