#[path = "../userspace/programs/src/blauncher/catalog.rs"]
mod catalog;
#[path = "../userspace/programs/src/blauncher/node.rs"]
mod node;

#[test]
fn unfocused_launcher_does_not_claim_query_focus() {
    let value = node::value(&[], &[], "", None, 0..0, false, "/fonts/display.ttf", 18.0);
    assert!(value["focused"].is_null(), "focus must come from a FocusGained event: {value}");
}

#[test]
fn publishes_visible_rows_errors_and_empty_state() {
    let (entries, errors) = catalog::parse("Alpha\tFirst\tgui\t/bin/a\ninvalid\nBeta\tSecond\tterminal\t/bin/b\n");
    let found = catalog::filter(&entries, "");
    let value = node::value(&found, &errors, "", Some(1), 1..2, true, "/fonts/display.ttf", 18.0);
    assert_eq!(value, serde_json::json!({"query":"", "focused":"query", "selected":1, "count":2, "first":1,
        "rows":[{"name":"Beta","description":"Second","mode":"terminal"}],
        "errors":[{"line":2,"reason":"too few fields"}], "empty":null,
        "font":{"path":"/fonts/display.ttf","size":18.0}}));
    let value = node::value(&[], &errors, "missing", None, 0..0, true, "/fonts/display.ttf", 18.0);
    assert_eq!(value["rows"], serde_json::json!([]));
    assert_eq!(value["empty"], "No matches");
}
