//! Semantic tree page encoding shared by GUI producers and test tools.
use alloc::{borrow::ToOwned, format, string::{String, ToString}, vec::Vec};

use serde_json::{json, Value};

macro_rules! names {
    ($name:ident { $($variant:ident => $wire:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name { $($variant),+ }
        impl $name {
            fn wire(self) -> &'static str { match self { $(Self::$variant => $wire),+ } }
            fn parse(value: &str) -> Option<Self> { match value { $($wire => Some(Self::$variant),)+ _ => None } }
        }
    };
}
names!(Role {
    Window => "window", Button => "button", Checkbox => "checkbox", Slider => "slider",
    Textfield => "textfield", Label => "label", Text => "text", Tablist => "tablist",
    Tab => "tab", Menubar => "menubar", Menu => "menu", Menuitem => "menuitem",
    List => "list", Listitem => "listitem", Scrollbar => "scrollbar", ScrollThumb => "scrollthumb", Canvas => "canvas",
    Image => "image", Terminal => "terminal", Dialog => "dialog", Status => "status",
    Progressbar => "progressbar", Radio => "radio", Splitter => "splitter", Switch => "switch",
    Tooltip => "tooltip"
});
names!(Flag {
    Focused => "focused", Enabled => "enabled", Visible => "visible", Selected => "selected",
    Checked => "checked", Pressed => "pressed", Hovered => "hovered", Expanded => "expanded",
    Editable => "editable", Invalid => "invalid", Truncated => "truncated"
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub key: String,
    pub parent: Option<String>,
    pub role: Role,
    pub name: String,
    pub value: Value,
    pub bounds: [i64; 4],
    pub clip: [i64; 4],
    pub flags: Vec<Flag>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tree { pub root: Node, pub children: Vec<Node> }

impl Node {
    fn json(&self) -> Value {
        json!({"key": self.key, "parent": self.parent, "role": self.role.wire(),
            "name": self.name, "value": self.value, "bounds": self.bounds, "clip": self.clip,
            "flags": self.flags.iter().map(|flag| flag.wire()).collect::<Vec<_>>()})
    }
    fn parse(value: &Value) -> Result<Self, String> {
        let field = |name: &str| value.get(name).ok_or_else(|| format!("missing {name}"));
        let string = |name: &str| -> Result<String, String> {
            field(name)?.as_str().map(str::to_owned).ok_or_else(|| format!("invalid {name}"))
        };
        let rect = |name: &str| -> Result<[i64; 4], String> {
            let a = field(name)?.as_array().ok_or_else(|| format!("invalid {name}"))?;
            if a.len() != 4 { return Err(format!("invalid {name}")); }
            let mut out = [0; 4];
            for (slot, v) in out.iter_mut().zip(a) { *slot = v.as_i64().ok_or_else(|| format!("invalid {name}"))?; }
            Ok(out)
        };
        let parent = match field("parent")? { Value::Null => None, Value::String(s) => Some(s.clone()), _ => return Err("invalid parent".into()) };
        let role = Role::parse(&string("role")?).ok_or("invalid role")?;
        let flags = field("flags")?.as_array().ok_or("invalid flags")?.iter()
            .map(|v| v.as_str().and_then(Flag::parse).ok_or_else(|| "invalid flag".to_string()))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { key: string("key")?, parent, role, name: string("name")?,
            value: field("value")?.clone(), bounds: rect("bounds")?, clip: rect("clip")?, flags })
    }
}
impl Tree {
    /// Write a complete JSON document and terminator, keeping only whole children. Each child is
    /// encoded once, however many fit.
    pub fn write(&self, page: &mut [u8]) -> Result<usize, String> {
        const TAIL: &[u8] = b"]}\0";
        // The root's document up to its children, which come last.
        let open = |root: &Node| {
            let mut head = root.json().to_string();
            head.pop();
            head.push_str(",\"children\":[");
            head
        };
        // The children, and where each one ends.
        let (mut body, mut ends) = (String::new(), Vec::new());
        for child in &self.children {
            if !ends.is_empty() { body.push(','); }
            body.push_str(&child.json().to_string());
            if body.len() > page.len() { break; }
            ends.push(body.len());
        }
        let mut head = open(&self.root);
        let mut kept = body.len();
        if ends.len() < self.children.len() || head.len() + kept + TAIL.len() > page.len() {
            let mut root = self.root.clone();
            if !root.flags.contains(&Flag::Truncated) { root.flags.push(Flag::Truncated); }
            head = open(&root);
            let room = page.len().checked_sub(head.len() + TAIL.len()).ok_or("tree root does not fit")?;
            kept = ends.iter().rev().copied().find(|end| *end <= room).unwrap_or(0);
        }
        let mut at = 0;
        for part in [head.as_bytes(), &body.as_bytes()[..kept], TAIL] {
            page[at..at + part.len()].copy_from_slice(part);
            at += part.len();
        }
        Ok(at)
    }
    /// Parse the first NUL-terminated JSON document in a tree page.
    pub fn parse(page: &[u8]) -> Result<Self, String> {
        let end = page.iter().position(|&b| b == 0).ok_or("unterminated tree")?;
        let value: Value = serde_json::from_slice(&page[..end]).map_err(|e| e.to_string())?;
        let root = Node::parse(&value)?;
        let children = match value.get("children") {
            None => Vec::new(),
            Some(Value::Array(nodes)) => nodes.iter().map(Node::parse).collect::<Result<Vec<_>, _>>()?,
            Some(_) => return Err("invalid children".into()),
        };
        Ok(Self { root, children })
    }
}
