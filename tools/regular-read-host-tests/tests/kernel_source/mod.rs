//! Cut whole kernel functions out of their source for the fixtures.

/// The top-level function `name` in `source`, from its header line through
/// the closing brace at column 0 that ends it, whatever its visibility and
/// whatever follows it in the file.
pub fn item<'a>(source: &'a str, name: &str) -> &'a str {
    let mut start = 0;
    for line in source.split_inclusive('\n') {
        let header = match line.strip_prefix("pub") {
            Some(rest) if rest.starts_with('(') => rest.split_once(") ").map_or("", |(_, rest)| rest),
            Some(rest) => rest.strip_prefix(' ').unwrap_or(""),
            None => line,
        };
        if header.strip_prefix("fn ").and_then(|rest| rest.strip_prefix(name))
            .is_some_and(|rest| rest.starts_with('(') || rest.starts_with('<'))
        {
            let end = source[start..].find("\n}\n")
                .unwrap_or_else(|| panic!("`fn {name}` has no closing brace at column 0"));
            return &source[start..start + end + 2];
        }
        start += line.len();
    }
    panic!("no top-level `fn {name}` in the kernel source");
}
