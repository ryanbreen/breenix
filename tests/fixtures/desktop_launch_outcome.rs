extern crate self as libuitest;
#[path = "../../userspace/programs/src/guiapps_suite/launch_outcome.rs"]
mod launch_outcome;
pub mod tree {
    pub struct Node {
        pub key: String,
        pub value: serde_json::Value,
    }
    pub struct Tree {
        pub root: Node,
    }
}
use tree::{Node, Tree};

use serde_json::{json, Value};
struct App {
    complete: bool,
    failed: bool,
    closed: bool,
}
impl launch_outcome::Connection for App {
    fn expect_text(&mut self, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn type_line(&mut self, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn wait_node(&mut self, _: &str, _: impl Fn(&Value) -> bool) -> Result<(), String> {
        panic!("System Check uses the full tree")
    }
    fn wait_tree(&mut self, check: impl Fn(&Tree) -> bool) -> Result<Tree, String> {
        for state in ["pending", "running", "done"] {
            let tree = Tree {
                root: Node {
                    key: "rows".into(),
                    value: json!({"rows":[{"name":"Runner","state":state,"verdict":
    if state != "done" { "" } else if self.failed { "exit 1" } else { "pass" }}]}),
                },
            };
            if check(&tree) {
                assert_eq!(state, "done", "accepted an unfinished check");
                self.complete = true;
                return Ok(tree);
            }
        }
        Err("no completed outcome".into())
    }
    fn close_exit(&mut self) -> Result<(), String> {
        self.closed = true;
        if !self.complete {
            Err("active Runner cancelled: raw exit 256".into())
        } else if self.failed {
            Err("completed failure: raw exit 256".into())
        } else {
            Ok(())
        }
    }
}
fn main() {
    let mut operation = "attach";
    let mut success = App {
        complete: false,
        failed: false,
        closed: false,
    };
    launch_outcome::finish(&mut success, "System Check", "", &mut operation)
        .expect("launch-each must await the self-check outcome before close");
    assert!(success.closed);
    assert_eq!(operation, "close-exit");
    let mut failure = App {
        complete: false,
        failed: true,
        closed: false,
    };
    let error =
        launch_outcome::finish(&mut failure, "System Check", "", &mut operation).unwrap_err();
    assert!(
        error.contains("Runner") && error.contains("exit 1"),
        "{error}"
    );
    assert!(!failure.closed);
    assert_eq!(operation, "wait-outcome");
}
