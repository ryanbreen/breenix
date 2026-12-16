//! A named list of exact case IDs for a single selected boot.
pub(crate) fn validate(names: &[String], list: &[&str]) -> Result<(), String> {
    if list.is_empty() { return Err("empty selection".into()); }
    for (index, name) in list.iter().enumerate() {
        if list[..index].contains(name) || !names.iter().any(|s| s == name) {
            return Err(format!("duplicate or unknown case {name}"));
        }
    }
    Ok(())
}

pub(crate) fn includes(name: &str, only: Option<&str>, list: Option<&[&str]>) -> bool {
    match list {
        Some(list) => list.contains(&name),
        None => only.is_none_or(|id| id == name || name.split_once('/').is_some_and(|(cat, _)| cat == id)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_selection_is_exact_and_rejects_stale_names() {
        let names = ["a/x".to_string(), "a/y".to_string(), "b/x".to_string()];
        let selected = ["a/y", "b/x"];
        assert!(validate(&names, &selected).is_ok());
        assert!(validate(&names, &["a"]).is_err());
        assert!(validate(&names, &["a/y", "a/y"]).is_err());
        assert!(validate(&names, &["a/z"]).is_err());
        assert!(validate(&names, &[]).is_err());
        assert!(!includes("a/x", Some("focus"), Some(&selected)));
        assert!(includes("a/y", Some("focus"), Some(&selected)));
        assert!(includes("a/x", Some("a"), None));
        assert!(includes("a/x", Some("a/x"), None));
        assert!(!includes("a/x", Some("a/y"), None));
        assert!(includes("a/x", None, None));
    }
}
