use libuitest::tree::Tree;
use serde_json::Value;

pub(super) trait Connection {
    fn wait_tree(&mut self, predicate: impl Fn(&Tree) -> bool) -> Result<Tree, String>;
    fn wait_node(&mut self, key: &str, predicate: impl Fn(&Value) -> bool) -> Result<(), String>;
    fn expect_text(&mut self, expected: &str) -> Result<(), String>;
    fn type_line(&mut self, text: &str) -> Result<(), String>;
    fn close_exit(&mut self) -> Result<(), String>;
}

pub(super) fn finish(t: &mut impl Connection, name: &str, outcome: &str, operation: &mut &str) -> Result<(), String> {
    *operation = "wait-outcome";
    if name == "System Check" {
        // Opening bcheck starts its runner. Observe the result before
        // closing, since a close during a check truthfully cancels it.
        // The rows must finish and pass; a row that finished with
        // another verdict is named at once, not waited out to the
        // hang watchdog.
        let tree = t.wait_tree(|tree| tree.root.key == "rows" && tree.root.value["rows"].as_array()
            .is_some_and(|rows| !rows.is_empty() && rows.iter().all(|row| row["state"] == "done")))?;
        let rows = tree.root.value["rows"].as_array().ok_or("System Check rows missing")?;
        let failed: Vec<String> = rows.iter().filter(|row| row["verdict"] != "pass")
            .map(|row| format!("{}: {}", row["name"], row["verdict"])).collect();
        if !failed.is_empty() {
            return Err(format!("System Check rows did not pass: {}", failed.join(", ")));
        }
    }
    match outcome {
        "exit" => t.expect_text("[exited 0]")?,
        "shell" => t.expect_text("bsh />")?,
        "curl" => {
            t.expect_text("Usage: curl [OPTIONS] URL ...")?;
            t.expect_text("[exited 0]")?;
        }
        "less" => t.wait_node("grid", |v| v["lines"].as_array().is_some_and(|lines|
            lines.last().and_then(Value::as_str).is_some_and(|line|
                line.contains("Waiting for data... (^X or interrupt to abort)"))))?,
        "cat" => {
            *operation = "cat-type-line";
            t.type_line("launch-each-cat")?;
            *operation = "cat-wait-output";
            t.wait_node("grid", |v| v["lines"].as_array().is_some_and(|lines|
                lines.iter().filter(|line| line.as_str() == Some("launch-each-cat")).count() >= 2))?;
        }
        _ => {}
    }
    *operation = "close-exit";
    t.close_exit()?;
    Ok(())
}
