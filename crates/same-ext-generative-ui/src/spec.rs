//! `same-ui` document parsing: versioning, foreign-format adapters, inline
//! action hoisting and repair of JSON that is still streaming.

use anyhow::{bail, Result};
use serde_json::{Map, Value};

pub const SPEC_VERSION: u64 = 1;
const MAX_JSON_NESTING: usize = 96;
const MAX_ACTIONS: usize = 128;

/// Compatibility hook for other declarative formats (A2UI, json-render, ...).
/// An adapter returns a `same-ui` v1 document for input it recognises. Its
/// output goes through the same validation as native documents.
pub trait SpecAdapter: Send + Sync {
    fn adapt(&self, document: &Value) -> Option<Value>;
}

#[derive(Debug, Clone, Default)]
pub struct Spec {
    pub title: Option<String>,
    pub state: Map<String, Value>,
    pub computed: Map<String, Value>,
    pub actions: Map<String, Value>,
    pub view: Option<Value>,
}

#[derive(Debug, Clone)]
pub enum Parsed {
    Spec(Box<Spec>),
    UnsupportedVersion(String),
}

/// Closes a truncated JSON document at the last point where every retained
/// value is complete. Unterminated strings, numbers and keys are dropped.
pub fn repair_partial_json(source: &str) -> Option<String> {
    let mut stack: Vec<u8> = Vec::new();
    // Per open object: whether the next string is a value rather than a key.
    let mut after_colon: Vec<bool> = Vec::new();
    let mut safe: Option<(usize, Vec<u8>)> = None;
    let (mut in_string, mut escaped) = (false, false);
    for (i, byte) in source.bytes().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
                if stack.last() == Some(&b']') || after_colon.last() == Some(&true) {
                    safe = Some((i + 1, stack.clone()));
                }
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => {
                stack.push(if byte == b'{' { b'}' } else { b']' });
                after_colon.push(false);
                if stack.len() > MAX_JSON_NESTING {
                    return None;
                }
                safe = Some((i + 1, stack.clone()));
            }
            b'}' | b']' => {
                if stack.pop() != Some(byte) {
                    return None;
                }
                after_colon.pop();
                safe = Some((i + 1, stack.clone()));
            }
            b':' => {
                if let Some(last) = after_colon.last_mut() {
                    *last = true;
                }
            }
            b',' => {
                if let Some(last) = after_colon.last_mut() {
                    *last = false;
                }
                safe = Some((i, stack.clone()));
            }
            _ => {}
        }
    }
    let (end, open) = safe?;
    let mut repaired = source[..end].to_owned();
    repaired.extend(open.iter().rev().map(|b| char::from(*b)));
    Some(repaired)
}

/// Moves inline action objects into `actions`, leaving their generated name, so
/// action IDs stay stable while nodes are shown and hidden.
fn hoist_actions(value: &mut Value, actions: &mut Map<String, Value>, next: &mut usize) {
    match value {
        Value::Array(items) => {
            for item in items {
                hoist_actions(item, actions, next);
            }
        }
        Value::Object(object) => {
            for (key, child) in object.iter_mut() {
                if key == "action" && child.is_object() && actions.len() < MAX_ACTIONS {
                    *next += 1;
                    let name = format!("_{next}");
                    actions.insert(name.clone(), child.take());
                    *child = name.into();
                } else {
                    hoist_actions(child, actions, next);
                }
            }
        }
        _ => {}
    }
}

fn object(document: &mut Map<String, Value>, key: &str) -> Map<String, Value> {
    match document.remove(key) {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

/// Parses a block body. While `streaming`, truncated JSON yields its complete
/// prefix (possibly an empty spec) instead of an error.
pub fn parse_spec(
    source: &str,
    streaming: bool,
    adapters: &[Box<dyn SpecAdapter>],
) -> Result<Parsed> {
    if source.len() > same_ext_api::MAX_CHAT_INLINE_BLOCK_BYTES {
        bail!("block exceeds byte limit");
    }
    let mut document: Value = match serde_json::from_str(source) {
        Ok(value) => value,
        Err(error) if streaming => repair_partial_json(source)
            .and_then(|json| serde_json::from_str(&json).ok())
            .or_else(|| error.is_eof().then(|| Value::Object(Map::new())))
            .ok_or(error)?,
        Err(error) => return Err(error.into()),
    };
    if let Some(adapted) = adapters.iter().find_map(|a| a.adapt(&document)) {
        document = adapted;
    }
    let Value::Object(mut document) = document else {
        bail!("a same-ui block must be a JSON object");
    };
    if let Some(version) = document.get("version") {
        if version.as_u64() != Some(SPEC_VERSION) {
            return Ok(Parsed::UnsupportedVersion(version.to_string()));
        }
    }
    let mut actions = object(&mut document, "actions");
    let mut view = document.remove("view").or_else(|| document.remove("root"));
    if let Some(view) = &mut view {
        hoist_actions(view, &mut actions, &mut 0);
    }
    Ok(Parsed::Spec(Box::new(Spec {
        title: document
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_owned),
        state: object(&mut document, "state"),
        computed: object(&mut document, "computed"),
        actions,
        view,
    })))
}
