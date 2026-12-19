//! Per-program suite manifests, fixture trees and byte-exact golden comparisons.
#![forbid(unsafe_code)]

mod fixture;
mod fuzz;
mod golden;
pub mod json;
mod steps;
mod tree;
pub use fuzz::Fuzz;
pub use steps::{Script, Step};

pub use fixture::Fixture;
pub use golden::{expand_versions, first_difference, normalize_stderr, Goldens, MAX_OUTPUT};

use json::Json;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::time::Duration;

pub struct Suite {
    pub program: String,
    pub binary: String,
    pub cases: Vec<Case>,
}

pub struct Case {
    pub id: String,
    pub source: String,
    pub argv: Vec<OsString>,
    pub fixture: Option<String>,
    pub env: BTreeMap<String, OsString>,
    pub timeout: Duration,
    pub stdout: Stdout,
    pub script: Option<Script>,
    pub tree: BTreeMap<std::path::PathBuf, bool>,
    pub cross_decode: bool,
    pub fuzz: Option<Fuzz>,
}

#[derive(Clone, Copy)]
pub enum Stdout {
    Capture,
    Prefix(usize),
    Closed,
}

pub fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.split('-').all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

/// Cargo package stems can also separate words with underscores.
/// Cases and fixture names continue to use identifier().
pub fn package_name(value: &str) -> bool {
    value.split('_').all(identifier)
}

impl Suite {
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut fields = Fields::new(Json::parse(text)?)?;
        if fields.integer("format")? != Some(1) {
            return Err("suite format must be 1".into());
        }
        let program = fields.required_string("program")?;
        let binary = fields.required_string("binary")?;
        if !package_name(&program) || !package_name(&binary) {
            return Err("invalid program or binary name".into());
        }
        fields.string("provenance")?;
        let mut seen = BTreeSet::new();
        let mut cases = Vec::new();
        for value in fields.array("cases")? {
            let mut row = Fields::new(value)?;
            let fuzz = row.0.remove("fuzz").map(Fuzz::parse).transpose()?;
            for index in 0..fuzz.as_ref().map_or(1, |f| f.count) {
                let mut case = Case::parse(Fields(row.0.clone()))?;
                if let Some(spec) = &fuzz {
                    if case.script.is_some()
                        || case.cross_decode
                        || !matches!(case.stdout, Stdout::Capture)
                        || case.env.keys().any(|name| name.starts_with("BTEST_"))
                    {
                        return Err("fuzz requires an ordinary stdin case".into());
                    }
                    case.fuzz = Some(spec.at(index));
                    case.id = format!("{}-{index}", case.id);
                }
                if !seen.insert(case.id.clone()) {
                    return Err(format!("duplicate case {}", case.id));
                }
                cases.push(case);
            }
        }
        fields.finish()?;
        if cases.is_empty() {
            return Err("suite has no cases".into());
        }
        Ok(Self {
            program,
            binary,
            cases,
        })
    }
}

impl Case {
    pub fn input_id(&self) -> &str {
        if self.fuzz.is_some() {
            self.id.rsplit_once('-').unwrap().0
        } else {
            &self.id
        }
    }

    fn parse(mut fields: Fields) -> Result<Self, String> {
        let id = fields.name("id")?;
        let source = fields.required_string("source")?;
        if source != "gnu" && source != "manual" {
            return Err(format!("{id}: source must be gnu or manual"));
        }
        let argv = fields
            .array("argv")?
            .into_iter()
            .map(|value| native("argv entry", value))
            .collect::<Result<_, _>>()?;
        let fixture = fields.string("fixture")?;
        if let Some(name) = &fixture {
            if !identifier(name) {
                return Err(format!("{id}: invalid fixture name"));
            }
        }
        let timeout_ms = fields.integer("timeout_ms")?.unwrap_or(5000);
        if !(1..=60_000).contains(&timeout_ms) {
            return Err(format!("{id}: timeout_ms must be in 1..=60000"));
        }
        let stdout = match (
            fields.integer("stdout_prefix_bytes")?,
            fields.boolean("stdout_closed")?,
        ) {
            (Some(n), false) if (1..=MAX_OUTPUT as u64).contains(&n) => Stdout::Prefix(n as usize),
            (None, true) => Stdout::Closed,
            (None, false) => Stdout::Capture,
            _ => return Err(format!("{id}: invalid stdout settings")),
        };
        let mut env = BTreeMap::new();
        if let Some(value) = fields.0.remove("env") {
            for (name, value) in Fields::new(value)?.0 {
                if name.is_empty() || name.contains(['=', '\0']) {
                    return Err(format!("{id}: invalid environment variable {name:?}"));
                }
                env.insert(name, native("environment value", value)?);
            }
        }
        let script = fields.0.remove("steps").map(Script::parse).transpose()?;
        let tree = tree::parse(&mut fields)?;
        let cross_decode = fields.boolean("cross_decode")?;
        if cross_decode
            && (source != "gnu"
                || !tree.is_empty()
                || script.is_some()
                || fixture.is_some()
                || !matches!(stdout, Stdout::Capture))
        {
            return Err(format!(
                "{id}: cross_decode requires a GNU stdin-to-stdout case"
            ));
        }
        if script.is_some()
            // bcapture records either a terminal or a tree.
            && (!tree.is_empty() && source == "gnu"
                || !matches!(stdout, Stdout::Capture)
                || env.contains_key("BTEST_TERMINAL")
                || env.contains_key("BTEST_KMSG"))
        {
            return Err(format!("{id}: incompatible terminal capture modes"));
        }
        fields.finish()?;
        Ok(Self {
            tree,
            cross_decode,
            fuzz: None,
            script,
            id,
            source,
            argv,
            fixture,
            env,
            timeout: Duration::from_millis(timeout_ms),
            stdout,
        })
    }
}

// JSON strings remain literal. A single hex field represents native bytes.
fn native(key: &str, value: Json) -> Result<OsString, String> {
    if let Json::Object(map) = value {
        let mut fields = Fields(map);
        let bytes = fixture::decode_hex(&fields.required_string("hex")?)?;
        fields.finish()?;
        if bytes.contains(&0) {
            return Err(format!("{key} contains NUL"));
        }
        Ok(OsString::from_vec(bytes))
    } else {
        as_string(key, value).map(Into::into)
    }
}

fn as_string(key: &str, value: Json) -> Result<String, String> {
    match value {
        Json::String(value) if !value.contains('\0') => Ok(value),
        _ => Err(format!("{key} must be a string without NUL")),
    }
}

struct Fields(BTreeMap<String, Json>);

impl Fields {
    fn native(&mut self, key: &str) -> Result<OsString, String> {
        native(
            key,
            self.0.remove(key).ok_or_else(|| format!("missing {key}"))?,
        )
    }
    fn new(value: Json) -> Result<Self, String> {
        match value {
            Json::Object(fields) => Ok(Self(fields)),
            _ => Err("expected a JSON object".into()),
        }
    }

    fn name(&mut self, key: &str) -> Result<String, String> {
        let value = self.required_string(key)?;
        if !identifier(&value) {
            return Err(format!("{key} must be kebab-case"));
        }
        Ok(value)
    }

    fn required_string(&mut self, key: &str) -> Result<String, String> {
        self.string(key)?.ok_or_else(|| format!("missing {key}"))
    }

    fn string(&mut self, key: &str) -> Result<Option<String>, String> {
        match self.0.remove(key) {
            None | Some(Json::Null) => Ok(None),
            Some(value) => as_string(key, value).map(Some),
        }
    }

    fn array(&mut self, key: &str) -> Result<Vec<Json>, String> {
        match self.0.remove(key) {
            Some(Json::Array(items)) => Ok(items),
            _ => Err(format!("{key} must be an array")),
        }
    }

    fn integer(&mut self, key: &str) -> Result<Option<u64>, String> {
        match self.0.remove(key) {
            None => Ok(None),
            Some(Json::Number(value)) => value
                .parse()
                .map(Some)
                .map_err(|_| format!("{key} must be a nonnegative integer")),
            _ => Err(format!("{key} must be a nonnegative integer")),
        }
    }

    fn boolean(&mut self, key: &str) -> Result<bool, String> {
        match self.0.remove(key) {
            None => Ok(false),
            Some(Json::Bool(flag)) => Ok(flag),
            _ => Err(format!("{key} must be a boolean")),
        }
    }

    fn finish(self) -> Result<(), String> {
        if let Some(key) = self.0.keys().next() {
            return Err(format!("unsupported field {key:?}"));
        }
        Ok(())
    }
}

#[test]
fn underscored_package_keeps_strict_case_ids() {
    let suite = r#"{"format":1,"program":"kbd_mode","binary":"kbd_mode","cases":[{"id":"set-mode","argv":[],"source":"manual"}]}"#;
    assert!(Suite::parse(suite).is_ok());
    for invalid in ["kbd__mode", "_mode", "kbd_", "../mode"] {
        assert!(Suite::parse(&suite.replace("kbd_mode", invalid)).is_err());
    }
    assert!(Suite::parse(&suite.replace("set-mode", "set_mode")).is_err());
}
