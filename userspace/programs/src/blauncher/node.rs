use super::catalog::{Entry, Mode, ParseError};
use serde_json::{json, Value};
use std::ops::Range;

/// The launcher's state: the query, how many programs it found, and the ones in view.
#[allow(clippy::too_many_arguments)]
pub fn value(found: &[&Entry], errors: &[ParseError], query: &str, selected: Option<usize>, visible: Range<usize>, focused: bool, font_path: &str, font_size: f32) -> Value {
    let first = visible.start;
    let rows: Vec<_> = found[visible].iter().map(|entry| json!({
        "name": entry.name, "description": entry.description,
        "mode": match entry.mode { Mode::Gui => "gui", Mode::Terminal => "terminal" },
    })).collect();
    let empty = if found.is_empty() { Some("No matches") } else { None };
    let errors: Vec<_> = errors.iter().map(|error| json!({"line": error.line, "reason": error.reason})).collect();
    json!({"query": query, "focused": if focused { Some("query") } else { None }, "selected": selected, "count": found.len(), "first": first, "rows": rows, "errors": errors, "empty": empty, "font": {"path": font_path, "size": font_size}})
}
